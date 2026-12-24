// SPDX-License-Identifier: MPL-2.0
//! Bounded, non-destructive manual drawing documents. Renderers clip these
//! background-pixel objects to the current region without rewriting geometry.
use crate::{
    Asset, AssetKind, CoreError, Drawing, DrawingBatchEdit, DrawingEdit, DrawingHistory,
    DrawingKind, DrawingStep, Region,
};
use std::collections::HashSet;

type Result<T> = std::result::Result<T, CoreError>;
const MAX_OBJECTS: usize = 256;
// A single atomic replacement may remove every old object and insert every
// retained fragment. The document still contains at most MAX_OBJECTS objects.
const MAX_BATCH_EDITS: usize = 2 * MAX_OBJECTS;
const MAX_POINTS: usize = 4096;
const MAX_ACTIONS: usize = 128;
const MAX_DOCUMENT_BYTES: usize = 4 * 1024 * 1024;
const MAX_HISTORY_BYTES: usize = 4 * 1024 * 1024;

// Measure the exact wire representation without allocating a second multi-MiB
// copy of every drawing/history during validation and persistence.
fn serialized_size(value: &(impl serde::Serialize + ?Sized)) -> Result<usize> {
    struct Counter(usize);
    impl std::io::Write for Counter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.checked_add(bytes.len())
                .ok_or_else(|| std::io::Error::other("drawing size overflow"))?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }
    let mut counter = Counter(0);
    serde_json::to_writer(&mut counter, value)?;
    Ok(counter.0)
}

pub(crate) enum Mutation {
    Add(Drawing),
    ManualBatch(Vec<Drawing>),
    AppendBatch(Vec<Drawing>),
    Duplicate(Vec<String>, crate::DrawingPoint),
    Update(Drawing),
    UpdateBatch(Vec<Drawing>),
    EraseStrokes(Vec<crate::DrawingStrokeErase>),
    Remove(String),
    RemoveBatch(Vec<String>),
    Undo,
    Redo,
}

fn invalid(message: &str) -> CoreError {
    CoreError::Invalid(message.into())
}

pub(crate) fn next_revision(region: &Region) -> Result<u64> {
    region
        .drawing_revision
        .checked_add(1)
        .ok_or_else(|| invalid("绘制修订号超出范围"))
}

/// Validate the literal rich-text wire at every document/raster boundary.
/// Runs cannot replace the source text, inject markup or grow an empty document.
pub fn validate_text_runs(text: &str, runs: Option<&[crate::DrawingTextRun]>) -> Result<()> {
    let Some(runs) = runs else { return Ok(()) };
    if runs.is_empty() || runs.len() > text.chars().count().min(2000) {
        return Err(invalid("文字片段数量无效"));
    }
    let mut offset = 0usize;
    for run in runs {
        let end = offset.checked_add(run.text.len()).ok_or_else(|| invalid("文字片段过长"))?;
        if run.text.is_empty() || text.get(offset..end) != Some(run.text.as_str()) {
            return Err(invalid("文字片段与原文不一致"));
        }
        if let Some(color) = &run.color {
            let bytes = color.as_bytes();
            if bytes.len() != 7 || bytes[0] != b'#' || !bytes[1..].iter().all(u8::is_ascii_hexdigit) {
                return Err(invalid("文字片段颜色必须为 #RRGGBB"));
            }
        }
        offset = end;
    }
    if offset != text.len() {
        return Err(invalid("文字片段没有覆盖完整原文"));
    }
    Ok(())
}

fn validate_object(object: &Drawing, width: f64, height: f64) -> Result<()> {
    if let Some(origin) = &object.origin {
        crate::visual_annotations::validate_origin(origin)?;
    }
    if uuid::Uuid::parse_str(&object.id).is_err() {
        return Err(invalid("绘制对象标识无效"));
    }
    if object.kind != DrawingKind::Rich && object.rich.is_some() {
        return Err(invalid("普通绘制不能携带富标注布局"));
    }
    if object.kind != DrawingKind::Text && (object.text_style.is_some() || object.text_runs.is_some()) {
        return Err(invalid("只有文字对象可以设置文字样式"));
    }
    let color = object.color.as_bytes();
    if color.len() != 7 || color[0] != b'#' || !color[1..].iter().all(u8::is_ascii_hexdigit) {
        return Err(invalid("绘制颜色必须为 #RRGGBB"));
    }
    if !object.stroke_width.is_finite() || !(0.5..=64.).contains(&object.stroke_width) {
        return Err(invalid("绘制线宽需为 0.5 至 64 像素"));
    }
    let count = object.points.len();
    let valid_count = match object.kind {
        DrawingKind::Pen | DrawingKind::Highlighter => (1..=MAX_POINTS).contains(&count),
        DrawingKind::Text => (1..=2).contains(&count),
        DrawingKind::Number => count == 1,
        _ => count == 2,
    };
    let floating = object
        .rich
        .as_ref()
        .is_some_and(|r| r.kind == crate::RichKind::Extracted || r.parent_id.is_some());
    if !valid_count
        || object.points.iter().any(|p| {
            !p.x.is_finite()
                || !p.y.is_finite()
                || p.x < if floating { -width * 16. } else { 0. }
                || p.y < if floating { -height * 16. } else { 0. }
                || p.x > if floating { width * 16. } else { width }
                || p.y > if floating { height * 16. } else { height }
        })
    {
        return Err(invalid("绘制点数或背景像素坐标无效"));
    }
    match object.kind {
        DrawingKind::Rich => {
            let reference = object
                .rich
                .as_ref()
                .ok_or_else(|| invalid("富标注缺少布局引用"))?;
            crate::rich_annotations::validate_ref_shape(reference)?;
            let a = object.points[0];
            let b = object.points[1];
            let w = b.x - a.x;
            let h = b.y - a.y;
            let first = w * f64::from(reference.height);
            let second = h * f64::from(reference.width);
            if (reference.kind.is_raster_edit() == object.origin.is_some())
                || object.text.is_some()
                || object.font_size.is_some()
                || object.color != crate::RICH_DRAWING_COLOR
                || object.stroke_width != crate::RICH_DRAWING_STROKE_WIDTH
                || w <= 0.
                || h <= 0.
                || (first - second).abs() > first.abs().max(second.abs()) * 1e-6
                || (reference.kind == crate::RichKind::Repair
                    && reference.parent_id.is_none()
                    && ((w - f64::from(reference.width)).abs() > 1e-6
                        || (h - f64::from(reference.height)).abs() > 1e-6))
            {
                return Err(invalid("富标注需保持来源、固定样式及等比正向矩形"));
            }
        }
        DrawingKind::Number => {
            let text = object.text.as_deref().unwrap_or_default();
            if text.is_empty()
                || text.len() > 4
                || text.starts_with('0')
                || !text.bytes().all(|c| c.is_ascii_digit())
                || object
                    .font_size
                    .is_none_or(|size| !size.is_finite() || !(22. ..=64.).contains(&size))
            {
                return Err(invalid("序号需为 1 至 9999，直径需为 22 至 64 像素"));
            }
        }
        DrawingKind::Text => {
            if count == 2 && (object.points[1].x <= object.points[0].x || object.points[1].y <= object.points[0].y) {
                return Err(invalid("文字框宽高必须大于零"));
            }
            let text = object
                .text
                .as_deref()
                .ok_or_else(|| invalid("文字对象缺少文本"))?;
            if text.trim().is_empty()
                || text.chars().count() > 2000
                || text.chars().any(|c| c.is_control() && c != '\n')
            {
                return Err(invalid("绘制文字需为 1 至 2000 字，不能包含控制字符"));
            }
            let size = object
                .font_size
                .ok_or_else(|| invalid("文字对象缺少字号"))?;
            if !size.is_finite() || !(6. ..=256.).contains(&size) {
                return Err(invalid("绘制字号需为 6 至 256 像素"));
            }
            validate_text_runs(text, object.text_runs.as_deref())?;
        }
        _ if object.text.is_some() || object.font_size.is_some() => {
            return Err(invalid("非文字对象不能携带文本或字号"))
        }
        DrawingKind::Line | DrawingKind::Arrow if object.points[0] == object.points[1] => {
            return Err(invalid("直线或箭头不能只有一个位置"))
        }
        DrawingKind::Rect | DrawingKind::Ellipse | DrawingKind::Mosaic | DrawingKind::Mark
            if object.points[0].x == object.points[1].x
                || object.points[0].y == object.points[1].y =>
        {
            return Err(invalid("图形宽高必须大于零"))
        }
        _ => {}
    }
    if object.kind == DrawingKind::Mosaic
        && (!(6. ..=40.).contains(&object.stroke_width) || object.stroke_width.fract() != 0.)
    {
        return Err(invalid("马赛克块大小需为 6 至 40 的整数"));
    }
    if object.kind == DrawingKind::Mosaic
        && (width > 16384. || height > 16384. || width * height > 32. * 1024. * 1024.)
    {
        return Err(invalid(
            "马赛克背景最多支持 3200 万像素，单边不超过 16384 像素",
        ));
    }
    Ok(())
}

fn validate_objects(objects: &[Drawing], width: f64, height: f64) -> Result<()> {
    if objects.len() > MAX_OBJECTS || serialized_size(objects)? > MAX_DOCUMENT_BYTES {
        return Err(invalid("此选区的绘制内容过多"));
    }
    let mut ids = HashSet::new();
    for object in objects {
        if !ids.insert(&object.id) {
            return Err(invalid("绘制对象标识重复"));
        }
        validate_object(object, width, height)?;
        if let Some(id) = object.rich.as_ref().and_then(|r| r.parent_id.as_ref()) {
            if !objects.iter().any(|p| {
                &p.id == id
                    && p.rich
                        .as_ref()
                        .is_some_and(|r| r.kind == crate::RichKind::Extracted)
            }) {
                return Err(invalid("修补图层缺少原图"));
            }
        }
    }
    Ok(())
}

fn apply_edit(objects: &mut Vec<Drawing>, edit: &DrawingEdit, forward: bool) -> Result<()> {
    let (before, after) = if forward {
        (&edit.before, &edit.after)
    } else {
        (&edit.after, &edit.before)
    };
    match (before, after) {
        (None, Some(value))
            if edit.index <= objects.len() && !objects.iter().any(|o| o.id == value.id) =>
        {
            objects.insert(edit.index, value.clone());
        }
        (Some(expected), None) if objects.get(edit.index) == Some(expected) => {
            objects.remove(edit.index);
        }
        (Some(expected), Some(value))
            if expected.id == value.id && objects.get(edit.index) == Some(expected) =>
        {
            objects[edit.index] = value.clone();
        }
        _ => return Err(invalid("绘制历史与当前对象不一致")),
    }
    Ok(())
}

fn apply_step(objects: &mut Vec<Drawing>, step: &DrawingStep, forward: bool) -> Result<()> {
    if forward {
        for edit in step.edits() {
            apply_edit(objects, edit, true)?;
        }
    } else {
        for edit in step.edits().iter().rev() {
            apply_edit(objects, edit, false)?;
        }
    }
    Ok(())
}

/// Validate the same persisted edits without cloning the points/text of every
/// historical object. References remain owned by the immutable region being
/// checked; mutation still uses the owned apply_step path above.
fn replay_step<'a>(objects: &mut Vec<&'a Drawing>, step: &'a DrawingStep, forward: bool) -> Result<()> {
    let apply = |objects: &mut Vec<&'a Drawing>, edit: &'a DrawingEdit| -> Result<()> {
        let (before, after) = if forward {
            (&edit.before, &edit.after)
        } else {
            (&edit.after, &edit.before)
        };
        match (before, after) {
            (None, Some(value))
                if edit.index <= objects.len() && !objects.iter().any(|o| o.id == value.id) =>
            {
                objects.insert(edit.index, value);
            }
            (Some(expected), None) if objects.get(edit.index).copied() == Some(expected) => {
                objects.remove(edit.index);
            }
            (Some(expected), Some(value))
                if expected.id == value.id && objects.get(edit.index).copied() == Some(expected) =>
            {
                objects[edit.index] = value;
            }
            _ => return Err(invalid("绘制历史与当前对象不一致")),
        }
        Ok(())
    };
    if forward {
        for edit in step.edits() { apply(objects, edit)?; }
    } else {
        for edit in step.edits().iter().rev() { apply(objects, edit)?; }
    }
    Ok(())
}

pub(crate) fn validate(region: &Region, background: Option<&Asset>) -> Result<()> {
    if region.drawings.is_empty() && region.drawing_history.is_empty() {
        return Ok(());
    }
    let background = region
        .image_override
        .as_ref()
        .or(background)
        .filter(|b| b.kind == AssetKind::Image)
        .ok_or_else(|| invalid("绘制缺少图片背景"))?;
    let width = background
        .width
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid("绘制背景尺寸缺失"))? as f64;
    let height = background
        .height
        .filter(|v| *v > 0)
        .ok_or_else(|| invalid("绘制背景尺寸缺失"))? as f64;
    if region.drawing_revision == 0 {
        return Err(invalid("绘制修订号无效"));
    }
    validate_objects(&region.drawings, width, height)?;
    let history = &region.drawing_history;
    if history.undo.len() + history.redo.len() > MAX_ACTIONS
        || serialized_size(history)? > MAX_HISTORY_BYTES
    {
        return Err(invalid("绘制历史超过保留范围"));
    }
    for step in history.undo.iter().chain(&history.redo) {
        if step.edits().is_empty() || step.edits().len() > MAX_BATCH_EDITS {
            return Err(invalid("绘制批次无效"));
        }
        for edit in step.edits() {
            if edit.index >= MAX_OBJECTS || edit.before == edit.after {
                return Err(invalid("绘制历史无效"));
            }
            for object in edit.before.iter().chain(&edit.after) {
                validate_object(object, width, height)?;
            }
        }
    }
    // Persisted histories are data too: reject forged/misaligned operations at
    // open, rather than silently losing edits when the user later presses Undo.
    for (steps, forward) in [(&history.undo, false), (&history.redo, true)] {
        let mut replay: Vec<_> = region.drawings.iter().collect();
        for edit in steps.iter().rev() {
            replay_step(&mut replay, edit, forward)?;
            if replay.len() > MAX_OBJECTS {
                return Err(invalid("绘制历史对象过多"));
            }
        }
    }
    Ok(())
}

fn trim_history(history: &mut DrawingHistory) -> Result<()> {
    trim_history_to(history, MAX_ACTIONS, MAX_HISTORY_BYTES)
}

fn trim_history_to(history: &mut DrawingHistory, actions: usize, bytes: usize) -> Result<()> {
    let excess = history.undo.len().saturating_sub(actions);
    history.undo.drain(..excess);
    let mut size = serialized_size(history)?;
    let mut remove = 0;
    while size > bytes && history.undo.len() - remove > 1 {
        // Every removed array item also removes exactly one comma. Keep the
        // newest step, even if oversized, so the existing validator rejects it.
        size -= serialized_size(&history.undo[remove])? + 1;
        remove += 1;
    }
    history.undo.drain(..remove);
    Ok(())
}

pub(crate) fn apply(region: &mut Region, background: &Asset, mutation: Mutation) -> Result<bool> {
    if let Mutation::Duplicate(ids,offset)=mutation {
        if ids.is_empty() || ids.len()>48 || !offset.x.is_finite() || !offset.y.is_finite() || ids.iter().collect::<HashSet<_>>().len()!=ids.len() {return Err(invalid("复制对象或位移无效"));}
        let mut copies=Vec::new();
        for id in ids {
            let original=region.drawings.iter().find(|d|d.id==id).ok_or_else(||invalid("复制来源不存在"))?;
            if original.rich.as_ref().is_some_and(|r|r.kind==crate::RichKind::Repair || r.parent_id.is_some()) {return Err(invalid("修补图层跟随原对象，不能单独复制"));}
            let mut copy=original.clone();copy.id=uuid::Uuid::new_v4().to_string();
            for point in &mut copy.points {point.x+=offset.x;point.y+=offset.y;}
            copies.push(copy);
        }
        // Reuse registered immutable layouts; the caller cannot supply a forged
        // reference or origin. AppendBatch validates and records one undo step.
        return apply(region,background,Mutation::AppendBatch(copies));
    }
    if let Mutation::RemoveBatch(ids) = mutation {
        return remove_batch(region, background, ids);
    }
    if let Mutation::EraseStrokes(erasures) = mutation {
        return erase_strokes(region, background, erasures);
    }
    if let Mutation::UpdateBatch(values) = &mutation {
        return update_batch(region, background, values.clone(), true);
    }
    if let Mutation::Update(value) = &mutation {
        if region
            .drawings
            .iter()
            .any(|d| d.rich.as_ref().and_then(|r| r.parent_id.as_ref()) == Some(&value.id))
        {
            return update_batch(region, background, vec![value.clone()], false);
        }
    }
    if let Mutation::Remove(id) = &mutation {
        if region
            .drawings
            .iter()
            .any(|d| d.rich.as_ref().and_then(|r| r.parent_id.as_ref()) == Some(id))
        {
            let batch = region
                .drawings
                .iter()
                .enumerate()
                .rev()
                .filter(|(_, d)| {
                    &d.id == id || d.rich.as_ref().and_then(|r| r.parent_id.as_ref()) == Some(id)
                })
                .map(|(index, d)| DrawingEdit {
                    index,
                    before: Some(d.clone()),
                    after: None,
                })
                .collect();
            return commit_batch(region, background, batch);
        }
    }
    if let Mutation::ManualBatch(values) = mutation {
        // The editor may paste vector snapshots, never host-owned assets or origins.
        if values.iter().any(|d| d.origin.is_some() || d.kind == DrawingKind::Rich || d.rich.is_some()) {
            return Err(invalid("手绘不能指定 AI 来源"));
        }
        return apply(region, background, Mutation::AppendBatch(values));
    }
    if let Mutation::AppendBatch(values) = mutation {
        if values.is_empty() || values.len() > 48 {
            return Err(invalid("绘制批次无效"));
        }
        let start = region.drawings.len();
        let step = DrawingStep::Batch(DrawingBatchEdit {
            batch: values
                .into_iter()
                .enumerate()
                .map(|(offset, value)| DrawingEdit {
                    index: start + offset,
                    before: None,
                    after: Some(value),
                })
                .collect(),
        });
        apply_step(&mut region.drawings, &step, true)?;
        region.drawing_history.redo.clear();
        region.drawing_history.undo.push(step);
        trim_history(&mut region.drawing_history)?;
        region.drawing_revision = next_revision(region)?;
        validate(region, Some(background))?;
        return Ok(true);
    }
    let edit = match mutation {
        Mutation::Add(value) => {
            if value.origin.is_some() || value.kind == DrawingKind::Rich || value.rich.is_some() {
                return Err(invalid("手绘不能指定 AI 来源"));
            }
            if region.drawings.iter().any(|o| o.id == value.id) {
                return Err(invalid("绘制对象标识重复"));
            }
            DrawingEdit {
                index: region.drawings.len(),
                before: None,
                after: Some(value),
            }
        }
        Mutation::Update(value) => {
            let index = region
                .drawings
                .iter()
                .position(|o| o.id == value.id)
                .ok_or_else(|| invalid("绘制对象已不存在"))?;
            if region.drawings[index]
                .rich
                .as_ref()
                .is_some_and(|r| r.kind == crate::RichKind::Repair)
            {
                return Err(invalid("背景修补只能随历史撤销，不能移动"));
            }
            if region.drawings[index].origin != value.origin {
                return Err(invalid("不能更改绘制来源"));
            }
            if region.drawings[index].kind == DrawingKind::Rich || value.kind == DrawingKind::Rich {
                let mut geometry_only = region.drawings[index].clone();
                geometry_only.points = value.points.clone();
                if geometry_only != value {
                    return Err(invalid("富标注只能修改几何位置，不能替换布局或样式"));
                }
            }
            if region.drawings[index] == value {
                return Ok(false);
            }
            DrawingEdit {
                index,
                before: Some(region.drawings[index].clone()),
                after: Some(value),
            }
        }
        Mutation::Remove(id) => {
            let index = region
                .drawings
                .iter()
                .position(|o| o.id == id)
                .ok_or_else(|| invalid("绘制对象已不存在"))?;
            if region.drawings[index]
                .rich
                .as_ref()
                .is_some_and(|r| r.kind == crate::RichKind::Repair)
            {
                return Err(invalid("背景修补只能随历史撤销"));
            }
            DrawingEdit {
                index,
                before: Some(region.drawings[index].clone()),
                after: None,
            }
        }
        Mutation::Undo | Mutation::Redo => {
            let redo = matches!(mutation, Mutation::Redo);
            let edit = if redo {
                region.drawing_history.redo.pop()
            } else {
                region.drawing_history.undo.pop()
            };
            let Some(edit) = edit else {
                return Ok(false);
            };
            apply_step(&mut region.drawings, &edit, redo)?;
            if redo {
                region.drawing_history.undo.push(edit);
            } else {
                region.drawing_history.redo.push(edit);
            }
            region.drawing_revision = next_revision(region)?;
            validate(region, Some(background))?;
            return Ok(true);
        }
        Mutation::Duplicate(..) | Mutation::ManualBatch(_) | Mutation::AppendBatch(_) | Mutation::UpdateBatch(_) | Mutation::EraseStrokes(_) | Mutation::RemoveBatch(_) => {
            unreachable!("handled above")
        }
    };
    apply_edit(&mut region.drawings, &edit, true)?;
    region.drawing_history.redo.clear();
    region.drawing_history.undo.push(edit.into());
    trim_history(&mut region.drawing_history)?;
    region.drawing_revision = next_revision(region)?;
    validate(region, Some(background))?;
    Ok(true)
}

fn commit_batch(region: &mut Region, background: &Asset, batch: Vec<DrawingEdit>) -> Result<bool> {
    if batch.is_empty() {
        return Ok(false);
    }
    let step = DrawingStep::Batch(DrawingBatchEdit { batch });
    apply_step(&mut region.drawings, &step, true)?;
    region.drawing_history.redo.clear();
    region.drawing_history.undo.push(step);
    trim_history(&mut region.drawing_history)?;
    region.drawing_revision = next_revision(region)?;
    validate(region, Some(background))?;
    Ok(true)
}

fn remove_batch(region: &mut Region, background: &Asset, ids: Vec<String>) -> Result<bool> {
    if ids.is_empty() || ids.len() > MAX_OBJECTS {
        return Err(invalid("删除批次无效"));
    }
    let mut selected = HashSet::new();
    for id in &ids {
        if uuid::Uuid::parse_str(id).is_err() {
            return Err(invalid("绘制对象标识无效"));
        }
        if !selected.insert(id.as_str()) {
            return Err(invalid("删除对象重复"));
        }
        let object = region.drawings.iter().find(|object| &object.id == id)
            .ok_or_else(|| invalid("绘制对象已不存在"))?;
        if object.rich.as_ref().is_some_and(|reference| reference.kind == crate::RichKind::Repair) {
            return Err(invalid("背景修补只能随历史撤销"));
        }
    }
    // Match single Remove: an extracted parent's linked repairs travel with
    // it. Descending indices make the whole saved step exactly reversible.
    let batch = region.drawings.iter().enumerate().rev()
        .filter(|(_, object)| selected.contains(object.id.as_str())
            || object.rich.as_ref().and_then(|reference| reference.parent_id.as_deref())
                .is_some_and(|parent| selected.contains(parent)))
        .map(|(index, object)| DrawingEdit { index, before: Some(object.clone()), after: None })
        .collect();
    commit_batch(region, background, batch)
}

fn erase_strokes(
    region: &mut Region,
    background: &Asset,
    erasures: Vec<crate::DrawingStrokeErase>,
) -> Result<bool> {
    if erasures.is_empty() || erasures.len() > MAX_OBJECTS {
        return Err(invalid("擦除批次无效"));
    }
    let mut sources = HashSet::new();
    let mut ids: HashSet<String> = region.drawings.iter().map(|d| d.id.clone()).collect();
    let mut edits = Vec::new();
    let mut operations = Vec::new();
    for erase in erasures {
        if !sources.insert(erase.drawing_id.clone()) || erase.fragments.len() > MAX_OBJECTS {
            return Err(invalid("擦除笔迹重复或片段过多"));
        }
        let (index, old) = region
            .drawings
            .iter()
            .enumerate()
            .find(|(_, d)| d.id == erase.drawing_id)
            .ok_or_else(|| invalid("擦除笔迹已不存在"))?;
        if !matches!(
            old.kind,
            DrawingKind::Pen | DrawingKind::Highlighter | DrawingKind::Line
        ) {
            return Err(invalid("像素橡皮只处理画笔、荧光笔和直线"));
        }
        let mut values = Vec::new();
        for (part, fragment) in erase.fragments.into_iter().enumerate() {
            if part == 0 {
                if fragment.id != old.id {
                    return Err(invalid("首个笔迹片段需保留原标识"));
                }
            } else if !ids.insert(fragment.id.clone()) {
                return Err(invalid("笔迹片段标识重复"));
            }
            let mut next = old.clone();
            next.id = fragment.id;
            next.points = fragment.points;
            // No caller-controlled kind, color, width, text or origin is accepted.
            let source = region.image_override.as_ref().unwrap_or(background);
            validate_object(
                &next,
                f64::from(source.width.unwrap_or(0)),
                f64::from(source.height.unwrap_or(0)),
            )?;
            values.push(next);
        }
        if values.len() == 1 && &values[0] == old {
            continue;
        }
        operations.push((index, old.clone(), values));
    }
    // Remove all sources first, then insert their fragments in final layer
    // order. Interleaving removal/insertion could temporarily create index 256
    // even though a later removal makes the final document fit the limit.
    operations.sort_by_key(|(index, _, _)| std::cmp::Reverse(*index));
    let count = operations
        .iter()
        .try_fold(region.drawings.len(), |count, (_, _, values)| {
            count
                .checked_sub(1)
                .and_then(|n| n.checked_add(values.len()))
                .ok_or_else(|| invalid("笔迹片段过多"))
        })?;
    if count > MAX_OBJECTS {
        return Err(invalid("笔迹片段过多"));
    }
    for (index, old, _) in &operations {
        edits.push(DrawingEdit {
            index: *index,
            before: Some(old.clone()),
            after: None,
        });
    }
    let mut removed_before = 0;
    let mut inserted_before = 0;
    for (index, _, values) in operations.into_iter().rev() {
        let final_index = index - removed_before + inserted_before;
        removed_before += 1;
        inserted_before += values.len();
        for (offset, value) in values.into_iter().enumerate() {
            edits.push(DrawingEdit {
                index: final_index + offset,
                before: None,
                after: Some(value),
            });
        }
    }
    commit_batch(region, background, edits)
}
fn update_batch(
    region: &mut Region,
    background: &Asset,
    values: Vec<Drawing>,
    geometry_only: bool,
) -> Result<bool> {
    if values.is_empty() || values.len() > MAX_OBJECTS {
        return Err(invalid("绘制批次无效"));
    }
    let mut ids = HashSet::new();
    let mut batch = Vec::new();
    for value in &values {
        if !ids.insert(&value.id) {
            return Err(invalid("绘制对象标识重复"));
        }
        let (index, old) = region
            .drawings
            .iter()
            .enumerate()
            .find(|(_, d)| d.id == value.id)
            .ok_or_else(|| invalid("绘制对象已不存在"))?;
        if old
            .rich
            .as_ref()
            .is_some_and(|r| r.kind == crate::RichKind::Repair)
        {
            return Err(invalid("背景修补只能随原图移动"));
        }
        if old.origin != value.origin {
            return Err(invalid("不能更改绘制来源"));
        }
        if geometry_only || old.kind == DrawingKind::Rich || value.kind == DrawingKind::Rich {
            let mut expected = old.clone();
            expected.points = value.points.clone();
            if expected != *value {
                return Err(invalid("批量移动只能修改几何位置"));
            }
        }
        if old == value {
            continue;
        }
        batch.push(DrawingEdit {
            index,
            before: Some(old.clone()),
            after: Some(value.clone()),
        });
        if old
            .rich
            .as_ref()
            .is_some_and(|r| r.kind == crate::RichKind::Extracted)
        {
            if value.points.len() != 2 {
                return Err(invalid("原图几何无效"));
            }
            let a = old.points[0];
            let b = old.points[1];
            let next = value.points[0];
            if b.x <= a.x || b.y <= a.y {
                return Err(invalid("原图几何无效"));
            }
            let sx = (value.points[1].x - next.x) / (b.x - a.x);
            let sy = (value.points[1].y - next.y) / (b.y - a.y);
            for (index, child) in region.drawings.iter().enumerate().filter(|(_, d)| {
                d.rich.as_ref().and_then(|r| r.parent_id.as_ref()) == Some(&old.id)
            }) {
                let mut after = child.clone();
                for p in &mut after.points {
                    p.x = next.x + (p.x - a.x) * sx;
                    p.y = next.y + (p.y - a.y) * sy;
                }
                batch.push(DrawingEdit {
                    index,
                    before: Some(child.clone()),
                    after: Some(after),
                });
            }
        }
    }
    batch.sort_by_key(|e| e.index);
    commit_batch(region, background, batch)
}

#[cfg(test)]
mod history_replay_tests {
    use super::*;

    #[test]
    fn byte_count_and_linear_history_trim_match_literal_json_policy() {
        let steps: Vec<DrawingStep> = (0..12).map(|index| {
            let mut drawing = pen();
            drawing.text = Some(format!("中文\\\"\n\t{}", "𠮷".repeat(index * 5)));
            DrawingEdit { index, before: None, after: Some(drawing) }.into()
        }).collect();
        for count in 0..=steps.len() {
            let history = DrawingHistory { undo: steps[..count].to_vec(), redo: steps.iter().take(2).cloned().collect() };
            assert_eq!(serialized_size(&history).unwrap(), serde_json::to_vec(&history).unwrap().len());
            for actions in [1, 4, 128] {
                for bytes in [0, 128, 1024, 4096, MAX_HISTORY_BYTES] {
                    let mut expected = history.clone();
                    while expected.undo.len() > actions { expected.undo.remove(0); }
                    while serde_json::to_vec(&expected).unwrap().len() > bytes && expected.undo.len() > 1 {
                        expected.undo.remove(0);
                    }
                    let mut actual = history.clone();
                    trim_history_to(&mut actual, actions, bytes).unwrap();
                    assert_eq!(actual, expected);
                }
            }
        }
    }

    #[test]
    fn manual_paste_is_one_step_and_never_accepts_host_owned_layers() {
        let background=Asset{id:uuid::Uuid::new_v4().to_string(),name:"test.png".into(),kind:crate::AssetKind::Image,path:"test.png".into(),width:Some(640),height:Some(480),origin_x:None,origin_y:None,scale_factor:None,capture_coordinates:None};
        let mut region = Region::default();
        let mut forged = pen();
        forged.kind = DrawingKind::Rich;
        assert!(apply(&mut region, &background, Mutation::ManualBatch(vec![pen(), forged])).is_err());
        assert!(region.drawings.is_empty());
        let pasted = vec![pen(), pen()];
        apply(&mut region, &background, Mutation::ManualBatch(pasted.clone())).unwrap();
        assert_eq!(region.drawings, pasted);
        apply(&mut region, &background, Mutation::Undo).unwrap();
        assert!(region.drawings.is_empty());
        apply(&mut region, &background, Mutation::Redo).unwrap();
        assert_eq!(region.drawings, pasted);
    }

    #[test]
    fn duplicate_preserves_originals_and_undoes_the_entire_selection_once() {
        let background=Asset{id:uuid::Uuid::new_v4().to_string(),name:"test.png".into(),kind:crate::AssetKind::Image,path:"test.png".into(),width:Some(640),height:Some(480),origin_x:None,origin_y:None,scale_factor:None,capture_coordinates:None};
        let mut region=Region::default();let first=pen();let second=pen();
        apply(&mut region,&background,Mutation::Add(first.clone())).unwrap();
        apply(&mut region,&background,Mutation::Add(second.clone())).unwrap();
        let before=region.drawings.clone();let history=region.drawing_history.undo.len();
        apply(&mut region,&background,Mutation::Duplicate(vec![first.id.clone(),second.id.clone()],crate::DrawingPoint{x:30.,y:40.})).unwrap();
        assert_eq!(&region.drawings[..2],before);assert_eq!(region.drawings.len(),4);
        assert_ne!(region.drawings[2].id,first.id);assert_eq!(region.drawings[2].points[0],crate::DrawingPoint{x:31.,y:42.});
        assert_eq!(region.drawing_history.undo.len(),history+1);
        let copies=region.drawings.clone();apply(&mut region,&background,Mutation::Undo).unwrap();assert_eq!(region.drawings,before);
        apply(&mut region,&background,Mutation::Redo).unwrap();assert_eq!(region.drawings,copies);
        let unchanged=region.clone();assert!(apply(&mut region,&background,Mutation::Duplicate(vec![first.id.clone(),first.id],crate::DrawingPoint{x:0.,y:0.})).is_err());assert_eq!(region,unchanged);
    }

    fn pen() -> Drawing {
        Drawing {
            id: uuid::Uuid::new_v4().to_string(), kind: DrawingKind::Pen,
            color: "#112233".into(), stroke_width: 2.,
            points: vec![crate::DrawingPoint { x: 1., y: 2. }; MAX_POINTS],
            text: None, font_size: None, text_style: None, origin: None, rich: None,
         text_runs: None, }
    }

    #[test]
    fn replay_borrows_large_strokes_and_round_trips_batch_layer_order() {
        let first = pen();
        let second = pen();
        let replacement = pen();
        let mut moved = second.clone();
        moved.points[0].x = 3.;
        let step = DrawingStep::Batch(DrawingBatchEdit { batch: vec![
            DrawingEdit { index: 0, before: Some(first.clone()), after: None },
            DrawingEdit { index: 0, before: None, after: Some(replacement) },
            DrawingEdit { index: 1, before: Some(second.clone()), after: Some(moved) },
        ] });
        let mut replay = vec![&first, &second];
        replay_step(&mut replay, &step, true).unwrap();
        assert!(std::ptr::eq(replay[0], step.edits()[1].after.as_ref().unwrap()));
        assert!(std::ptr::eq(replay[1], step.edits()[2].after.as_ref().unwrap()));
        assert_eq!(replay[0].points.as_ptr(), step.edits()[1].after.as_ref().unwrap().points.as_ptr());
        replay_step(&mut replay, &step, false).unwrap();
        assert_eq!(replay, vec![&first, &second]);
        assert!(std::ptr::eq(replay[0], step.edits()[0].before.as_ref().unwrap()));
        assert!(std::ptr::eq(replay[1], step.edits()[2].before.as_ref().unwrap()));
    }

    #[test]
    fn replay_rejects_forged_before_duplicate_ids_and_wrong_layer_indexes() {
        let value = pen();
        let mut forged = value.clone();
        forged.points[0].x = 7.;
        let invalid = [
            DrawingEdit { index: 0, before: Some(forged), after: None },
            DrawingEdit { index: 0, before: None, after: Some(value.clone()) },
            DrawingEdit { index: 1, before: Some(value.clone()), after: None },
            DrawingEdit { index: 2, before: None, after: Some(pen()) },
            DrawingEdit { index: 0, before: Some(value.clone()), after: Some(pen()) },
            DrawingEdit { index: 0, before: None, after: None },
        ];
        for edit in invalid {
            let step = DrawingStep::Single(edit);
            let mut replay = vec![&value];
            assert!(replay_step(&mut replay, &step, true).is_err());
            assert_eq!(replay, vec![&value]);
        }
    }
}
