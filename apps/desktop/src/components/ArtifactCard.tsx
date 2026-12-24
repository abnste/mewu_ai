// SPDX-License-Identifier: MPL-2.0
import { t } from "../i18n";
import { createEffect, createMemo, createSignal, For, onCleanup, Show, untrack } from 'solid-js';
import { Code2, Copy, Download, File, Image, Link2, Maximize2, Pencil, Pin, Plus, RotateCcw, Trash2, Video, X } from 'lucide-solid';
import ObjectMoveGrip from './ObjectMoveGrip';
import { beginObjectDrag, type ObjectDrag } from '../extension-object-drag';
import {objectMoveGripPosition} from '../object-move-grip';
import type {ObjectTrashPort} from '../object-trash';
import type {DrawingFlush,RegisterDrawingFlush} from '../drawing-flush';
import {isBlackboardText} from '../blackboard-objects';
import {resizeBoardObject,type ResizeCorner} from '../blackboard-text';
import {moveImageObject,zoomImageObject} from '../image-object-geometry';
import BlackboardText from './BlackboardText';
import type { Asset, Drawing, ImageExportVariant, Region, SpaceItem } from '../contracts';
import { boardRepairRegion } from '../drawing-layout-preview';
import { assetUrl } from '../bridge';
import './video.css';
import TextArtifact from './TextArtifact';
import './image-object.css';
import VideoArtifact, { type VideoArtifactProps } from './VideoArtifact';
import DrawingLayer from './DrawingLayer';
import { imageAnnotationRegion } from '../image-annotations';
import ImageExportButton from './ImageExportButton';
import DocumentArtifact from './DocumentArtifact';
import {documentDisplay,type DocumentBounds} from '../document-layout';

interface Props {
  aiAvailable?: boolean;
  item: SpaceItem;
  active?: boolean;
  onActivate?: () => void;
  referenced: boolean;
  onReference: () => void;
  onRemove: () => void | Promise<void>;
  onUpdate: (item: SpaceItem) => void | Promise<void>;
  onExport?: () => void;
  onExportImage?: (variant: ImageExportVariant) => void;
  onCopy?: () => void;
  onAddRegion?: () => void;
  onPin?: () => Promise<boolean | void>;
  video?: Omit<VideoArtifactProps, 'item' | 'active'>;
  busy?: boolean;
  onOpenBlackboard?: () => void;
  sceneId?: string; onEditImage?: () => void; imageEditing?: boolean;
  blackboard?:boolean;interactive?:boolean;hovered?:boolean;trash?:ObjectTrashPort;onRegisterFlush?:RegisterDrawingFlush;
  boardSceneId?:string;onError?:(message:string)=>void;
  boardBackground?: Asset; boardRegion?: Region; boardDrawings?: () => Drawing[];
  onRegisterWheel?:(wheel:(event:WheelEvent)=>void)=>()=>void;
}

export default function ArtifactCard(props: Props) {
  const [position, setPosition] = createSignal({ x: props.item.x, y: props.item.y, width: props.item.width, height: props.item.height });
  const [failed, setFailed] = createSignal(false);
  createEffect(() => { props.item.asset.id; setFailed(false); });
  const [reload, setReload] = createSignal(0);
  const [moving, setMoving] = createSignal(false);
  const [pinning, setPinning] = createSignal(false);
  const [imageExportOpen, setImageExportOpen] = createSignal(false);
  const [viewport, setViewport] = createSignal({ width: innerWidth, height: innerHeight });
  const resized = () => setViewport({ width: innerWidth, height: innerHeight });
  window.addEventListener('resize', resized);
  let shell!: HTMLElement;
  let gestureToken = 0;
  let disposed = false;
  let disposeGesture: (() => void) | undefined;
  let gestureFlight:Promise<void>|undefined;
  let zoomTimer:ReturnType<typeof setTimeout>|undefined,zoomAsset:string|undefined;
  let textFlush:DrawingFlush|undefined;
  const objectFlush:DrawingFlush=async active=>{disposeGesture?.();await flushZoom();if(gestureFlight)await gestureFlight;if(textFlush)await textFlush(active);if(!active())throw Error('素材编辑已切换');};
  objectFlush.interacting=()=>Boolean(disposeGesture||gestureFlight||zoomAsset||pinning()||(textFlush&&textFlush.interacting?.()!==false));
  const unregisterFlush=props.onRegisterFlush?.(objectFlush);
  const unregisterWheel=props.onRegisterWheel?.(wheel);
  const activate = () => props.onActivate?.();
  // An isolated iframe does not bubble its pointer events into this document.
  // Its focus can still select this card without accessing the child document.
  const frameFocused = () => queueMicrotask(() => {
    if (!disposed && document.activeElement instanceof HTMLIFrameElement && shell?.contains(document.activeElement)) activate();
  });
  window.addEventListener('blur', frameFocused);
  onCleanup(() => {
    disposed = true;
    window.removeEventListener('resize', resized);
    window.removeEventListener('blur', frameFocused);
    shell?.removeEventListener('pointerdown', activate, true);
    shell?.removeEventListener('focusin', activate);
    gestureToken += 1;
    disposeGesture?.();
    clearTimeout(zoomTimer);
    unregisterFlush?.();unregisterWheel?.();
  });
  const savedPosition = () => ({ x: props.item.x, y: props.item.y, width: props.item.width, height: props.item.height });
  const persistedPosition = createMemo(() => `${props.item.x}:${props.item.y}:${props.item.width}:${props.item.height}`);
  createEffect(() => {
    persistedPosition();
    if (!untrack(moving)) setPosition(untrack(savedPosition));
  });
  const isDocument = () => props.item.asset.kind === 'html' || props.item.asset.kind === 'svg';
  const isVideo = () => props.item.asset.kind === 'video';
  const isImage = () => props.item.asset.kind === 'image';
  const repairs = createMemo(() => props.boardRegion && boardRepairRegion(props.boardRegion, props.item, props.boardDrawings?.()));
  const isRasterMedia = () => isImage() || isVideo();
  const documentIdentity=createMemo(()=>props.item.asset.id);
  const [documentBox,setDocumentBox]=createSignal<DocumentBounds>();
  const documentViewport=viewport;
  createEffect(()=>{documentIdentity();reload();setDocumentBox(undefined);});
  const documentSize=()=>documentDisplay(documentBox()??{x:0,y:0,...documentViewport()});
  const documentMeasured=(box:DocumentBounds)=>{
    if(!documentBox()){
      const vp=viewport(),p=position();
      setPosition({...p,x:Math.min(p.x,Math.max(0,1-box.width/vp.width)),y:Math.min(p.y,Math.max(0,1-box.height/vp.height))});
    }
    setDocumentBox(box);
  };
  const imageBox = createMemo(() => {
    const p = position(), vp = viewport(), ratio = (props.item.asset.width ?? 1) / (props.item.asset.height ?? 1);
    const width = Math.min(p.width * vp.width, p.height * vp.height * ratio);
    return { width, height: width / ratio };
  });
  const movePosition=()=>{const p=position(),vp=viewport();return objectMoveGripPosition({x:p.x*vp.width,y:p.y*vp.height,width:isRasterMedia()?imageBox().width:isDocument()?documentSize().width:p.width*vp.width},vp);};
  const controlPosition=()=>{const p=position(),vp=viewport(),left=p.x*vp.width,top=p.y*vp.height,width=documentSize().width;return{right:'auto',left:`${Math.max(4,Math.min(vp.width-56,left+width-56))-left}px`,top:`${Math.max(4,Math.min(vp.height-28,top+(width<176?28:4)))-top}px`};};

  async function flushZoom() {
    clearTimeout(zoomTimer);zoomTimer=undefined;
    if(gestureFlight)await gestureFlight;
    if(!zoomAsset)return;
    const assetId=zoomAsset;zoomAsset=undefined;
    if(disposed||props.item.asset.id!==assetId){setMoving(false);return;}
    const request=Promise.resolve().then(()=>props.onUpdate({...props.item,...position()}));gestureFlight=request;
    let saved = false;
    try { await request; saved = true; }
    catch (error) {
      // Keep the visible edit for a later flush instead of discarding it when
      // an exit preparation or storage write fails.
      if (!disposed && props.item.asset.id === assetId) zoomAsset = assetId;
      props.onError?.(error instanceof Error ? error.message : String(error));
      throw error;
    }
    finally {
      if (gestureFlight === request) gestureFlight = undefined;
      if (!disposed && (saved || props.item.asset.id !== assetId)) {
        setPosition(savedPosition()); setMoving(false);
      }
    }
  }
  async function editImage() {
    const id=props.item.id, assetId=props.item.asset.id;
    try { await flushZoom(); if(!disposed&&props.item.id===id&&props.item.asset.id===assetId)props.onEditImage?.(); }
    catch(error){props.onError?.(error instanceof Error?error.message:String(error));}
  }
  function wheel(event:WheelEvent) {
    if(!isRasterMedia()||props.busy||pinning()||gestureFlight||disposeGesture||disposed)return;
    if((event.target as Element | undefined)?.closest?.('button,input,textarea,[role="toolbar"]'))return;
    const p={...position(),width:imageBox().width/innerWidth,height:imageBox().height/innerHeight};
    const delta=event.deltaY*(event.deltaMode===1?16:event.deltaMode===2?innerHeight:1);
    const next=zoomImageObject(p,{x:event.clientX/innerWidth,y:event.clientY/innerHeight},delta,innerWidth,innerHeight);
    if(!next)return;event.preventDefault();event.stopPropagation();
    zoomAsset=props.item.asset.id;setMoving(true);setPosition(next);clearTimeout(zoomTimer);
    zoomTimer=setTimeout(()=>void flushZoom().catch(()=>{}),140);
  }
  async function pinObject() {
    if (!props.onPin || props.busy || pinning() || disposed) return;
    setPinning(true);
    try { await flushZoom(); if (!disposed) await props.onPin(); }
    catch (error) { if (!disposed) props.onError?.(error instanceof Error ? error.message : String(error)); }
    finally { if (!disposed) setPinning(false); }
  }

  const gesture = (event: PointerEvent, resize = false, control = false, corner?:ResizeCorner) => {
    if (props.busy || gestureFlight || zoomAsset || event.button !== 0 || (!resize && !control && (event.target as HTMLElement).closest('button'))) return;
    event.preventDefault(); event.stopPropagation();
    disposeGesture?.();
    const token = ++gestureToken;
    const target = event.currentTarget as HTMLElement;
    const start = isRasterMedia() ? { ...position(), width: imageBox().width / innerWidth, height: imageBox().height / innerHeight } : position();
    const startX = event.clientX, startY = event.clientY;
    const vw = window.innerWidth, vh = window.innerHeight;
    const videoMode = isVideo();
    let changed = false;
    let collection: ObjectDrag | undefined;
    if(props.blackboard&&!resize)props.trash?.begin();
    try{target.setPointerCapture(event.pointerId);}catch{props.trash?.cancel();return;}
    const move = (e: PointerEvent) => {
      if (!changed && Math.hypot(e.clientX - startX, e.clientY - startY) < 3) return;
      changed = true;
      if (!resize && !collection && props.sceneId) collection = beginObjectDrag({ source: { kind: 'item', sceneId: props.sceneId, itemId: props.item.id }, remove: props.onRemove });
      collection?.move({ x: e.clientX, y: e.clientY });
      setMoving(true);
      if(props.blackboard&&!resize)props.trash?.move({x:e.clientX,y:e.clientY});
      const dx = (e.clientX - startX) / vw, dy = (e.clientY - startY) / vh;
      if(!resize&&(isImage()||isDocument()||props.blackboard)){
        const extent=isDocument()?{...start,width:documentSize().width/vw,height:documentSize().height/vh}:start;
        const moved=moveImageObject(extent,dx,dy,vw,vh);
        setPosition(isDocument()?{...start,x:moved.x,y:moved.y}:moved);return;
      }
      if(resize&&corner){setPosition(resizeBoardObject(start,dx,dy,corner,vw,vh));return;}
      const minWidth = videoMode ? Math.min(64 / vw, 1 - start.x) : Math.min(240 / vw, .85);
      const minHeight = videoMode ? Math.min(48 / vh, 1 - start.y) : Math.min(160 / vh, .8);
      if (resize && isRasterMedia()) {
        const ratio = (props.item.asset.width ?? 1) / (props.item.asset.height ?? 1);
        const width = Math.min((1 - start.x) * vw, (1 - start.y) * vh * ratio, Math.max(48, start.width * vw + e.clientX - startX));
        setPosition({ ...start, width: width / vw, height: width / ratio / vh });
        return;
      }
      setPosition(resize ? {
        ...start,
        width: Math.max(minWidth, Math.min(1 - start.x - (videoMode ? 0 : .008), start.width + dx)),
        height: Math.max(minHeight, Math.min((videoMode ? 1 : .98) - start.y, start.height + dy)),
      } : {
        ...start,
        x: Math.max(videoMode ? 0 : .008, Math.min(1 - start.width - (videoMode ? 0 : .008), start.x + dx)),
        y: Math.max(videoMode ? 0 : .04, Math.min((videoMode ? 1 : .98) - start.height, start.y + dy)),
      });
    };
    const cleanup = () => {
      target.removeEventListener('pointermove', move);
      target.removeEventListener('pointerup', end);
      target.removeEventListener('pointercancel', end);
      target.removeEventListener('lostpointercapture', canceled);
      if (target.hasPointerCapture(event.pointerId)) target.releasePointerCapture(event.pointerId);
      if (disposeGesture === canceled) disposeGesture = undefined;
    };
    const end = async (e: PointerEvent) => {
      cleanup();
      if (disposed || token !== gestureToken) return;
      const collected = Boolean(e.type === 'pointerup' && collection?.finish({ x: e.clientX, y: e.clientY })); collection?.cancel();
      const remove=Boolean(props.blackboard&&!resize&&changed&&e.type==='pointerup'&&props.trash?.finish({x:e.clientX,y:e.clientY}));props.trash?.cancel();
      if (changed && e.type !== 'pointercancel' && !collected) {
        const request=Promise.resolve().then(()=>remove?props.onRemove():props.onUpdate({ ...props.item, ...position() }));
        // Removal owns the app's full flush; registering it here would wait on itself.
        if(!remove)gestureFlight=request;
        try { await request; }
        catch { /* The caller presents the error; the saved geometry remains authoritative. */ }
        finally{if(gestureFlight===request)gestureFlight=undefined;}
      }
      if (disposed || token !== gestureToken) return;
      // Clamping can commit the same geometry, leaving persistedPosition's memo
      // unchanged. Always reconcile after the commit, including rejected writes.
      setPosition(savedPosition());
      setMoving(false);
    };
    const canceled=()=>{cleanup();collection?.cancel();props.trash?.cancel();setPosition(savedPosition());setMoving(false);};
    disposeGesture = canceled;
    target.addEventListener('pointermove', move);
    target.addEventListener('pointerup', end);
    target.addEventListener('pointercancel', end);
    target.addEventListener('lostpointercapture', canceled);
  };

  return <section ref={node => { shell = node; node.addEventListener('pointerdown', activate, true); node.addEventListener('focusin', activate); }} class="artifact-card" classList={{ active: props.active, moving: moving(), 'video-artifact': props.item.asset.kind === 'video', 'image-object': isImage(), 'document-object':isDocument(), 'blackboard-object':props.blackboard,'blackboard-interactive':props.interactive,'blackboard-object-hovered':props.hovered }} tabindex={isImage() ? 0 : undefined}
    style={{ left: `${position().x * 100}%`, top: `${position().y * 100}%`, width: isRasterMedia() ? `${imageBox().width}px` : isDocument()?`${documentSize().width}px`:`${position().width * 100}%`, height: isRasterMedia() ? `${imageBox().height}px` : isDocument()?`${documentSize().height}px`:`${position().height * 100}%`, 'z-index': props.active ? 3 : undefined }}
    data-video-item={isVideo() ? props.item.id : undefined} data-video-scene={isVideo() ? props.video?.sceneId : undefined}
    aria-label={props.item.asset.name} onWheel={wheel} onPointerDown={e => { e.stopPropagation(); if (isImage()&&!props.blackboard) gesture(e); }} onDblClick={event => { if (isImage() && props.onOpenBlackboard && !props.busy && !(event.target as Element).closest('button')) {event.preventDefault();event.stopPropagation();props.onOpenBlackboard();} }}>
    <Show when={props.blackboard||isImage()||isDocument()||isVideo()}><ObjectMoveGrip label={t('移动对象')} disabled={props.busy} style={movePosition()} onPointerDown={event=>gesture(event,false,true)}/></Show>
    <Show when={props.blackboard&&isBlackboardText(props.item.asset)}><For each={['nw','ne','sw','se'] as ResizeCorner[]}>{corner=><div class={`blackboard-text-corner ${corner}`} aria-hidden="true" onPointerDown={event=>gesture(event,true,true,corner)} />}</For></Show>
    <Show when={!isImage()&&!isDocument()&&!isVideo()&&!props.blackboard}>
    <header class="artifact-header" onPointerDown={e => gesture(e)}>
      <Show when={isDocument()} fallback={<Show when={props.item.asset.kind === 'image'} fallback={<Show when={props.item.asset.kind === 'video'} fallback={<File size={14} />}><Video size={14} /></Show>}><Image size={14} /></Show>}><Code2 size={14} /></Show>
      <span class="artifact-title" title={props.item.asset.name}>{props.item.asset.name}</span>
      <Show when={props.onOpenBlackboard}><button class="icon-button compact" title={t("编辑黑板")} aria-label={t("编辑黑板")} disabled={props.busy} onClick={() => props.onOpenBlackboard?.()}><Pencil size={13} /></button></Show>
      <Show when={isDocument()}><button class="icon-button compact" title={t("重新载入")} aria-label={t("重新载入内容")} onClick={() => setReload(value => value + 1)}><RotateCcw size={13} /></button></Show>
      <button class="icon-button compact" title={t("移除")} aria-label={t("移除 {0}").replaceAll("{0}", () => String(props.item.asset.name))} disabled={props.busy} onClick={props.onRemove}><X size={14} /></button>
    </header>
    </Show>
    <Show when={isImage()&&(!props.blackboard||props.onPin||props.onExportImage)&&!props.imageEditing}><div class="image-object-tools" classList={{'image-export-open':imageExportOpen()}} role="toolbar" aria-label={t("图片工具")} onPointerDown={event => event.stopPropagation()}>
      <Show when={!props.blackboard}>
      <Show when={props.aiAvailable !== false}><button class="icon-button compact" classList={{ selected: props.referenced }} title={props.referenced ? t('取消引用') : t('引用')} aria-label={props.referenced ? t('取消引用') : t('引用')} disabled={props.busy} onClick={props.onReference}><Link2 size={15} /></button></Show>
      <Show when={props.onOpenBlackboard}><button class="icon-button compact" title={t('编辑黑板')} aria-label={t('编辑黑板')} disabled={props.busy} onClick={() => props.onOpenBlackboard?.()}><Pencil size={15} /></button></Show>
      <Show when={props.onEditImage&&!props.onOpenBlackboard}><button class="icon-button compact" title={t('绘制')} aria-label={t('绘制')} disabled={props.busy} onClick={()=>void editImage()}><Pencil size={15} /></button></Show>
      </Show>
      <Show when={props.onExportImage}><ImageExportButton compact title={t('保存')} scope={JSON.stringify([props.sceneId,props.item.id,props.item.asset])} disabled={props.busy} onOpenChange={setImageExportOpen} onSelect={variant=>props.onExportImage?.(variant)} /></Show>
      <Show when={props.onPin}><button class="icon-button compact" title={t('置顶')} aria-label={t('置顶')} disabled={props.busy||pinning()} onClick={() => void pinObject()}><Pin size={15} /></button></Show>
      <Show when={!props.blackboard}><button class="icon-button compact" title={t('移除')} aria-label={t('移除 {0}').replaceAll('{0}', () => props.item.asset.name)} disabled={props.busy} onClick={props.onRemove}><X size={15} /></button></Show>
    </div></Show>
    <Show when={isDocument()}><div class="document-object-tools" role="toolbar" aria-label={t('对象工具')} style={controlPosition()}>
      <button title={t('重新载入')} aria-label={t('重新载入内容')} disabled={props.busy} onClick={()=>setReload(value=>value+1)}><RotateCcw size={18}/></button>
      <button data-caption={t('移除')} title={t('移除')} aria-label={t('移除 {0}').replaceAll('{0}',()=>props.item.asset.name)} disabled={props.busy} onClick={props.onRemove}><X size={18}/></button>
    </div></Show>
    <div class="artifact-content">
      <Show when={props.item.asset.kind === 'image'}>
        <Show when={!failed()} fallback={<span class="inline-error">{t("无法打开图片")}</span>}>
          <img src={assetUrl(props.item.asset)} alt={props.item.asset.name} draggable={false} onError={() => setFailed(true)} />
          <Show when={props.item.imageAnnotations&&props.sceneId&&!props.imageEditing}><div class="image-annotations-layer"><DrawingLayer region={imageAnnotationRegion(props.item)} sceneId={props.sceneId} background={props.item.asset} imageItemId={props.item.id} /></div></Show>
          <Show when={repairs()}>{region => <div class="image-annotations-layer">
            <DrawingLayer region={region()} sourceRegion={props.boardRegion} sceneId={props.boardSceneId} background={props.boardBackground} itemRepairs />
          </div>}</Show>
        </Show>
      </Show>
      <Show when={props.item.asset.kind === 'video'}>
        <Show when={props.video}>{value => <VideoArtifact {...value()} item={props.item} blackboard={props.blackboard} active={Boolean(props.active && (!props.blackboard || props.interactive && !moving()))} onActivate={props.onActivate} leadingActions={<>
          <Show when={!props.blackboard}>
          <Show when={props.aiAvailable !== false}><button data-layout-id="reference" data-caption={t('引用')} class="capture-reference" classList={{ 'capture-referenced': props.referenced }} title={props.referenced?t('取消引用'):t('引用')} aria-label={props.referenced?t('取消引用'):t('引用')} disabled={props.busy} onClick={props.onReference}>@</button></Show>
          <Show when={props.onAddRegion}><button data-layout-id="add-region" data-caption={t('加选区')} title={t('加选区')} aria-label={t('加选区')} disabled={props.busy} onClick={props.onAddRegion}><Plus size={18}/></button></Show>
          <button data-layout-id="delete-region" data-caption={t('删除')} title={t('删除')} aria-label={t('移除 {0}').replaceAll('{0}',()=>props.item.asset.name)} disabled={props.busy} onClick={props.onRemove}><Trash2 size={17}/></button>
          </Show>
        </>} trailingActions={<>
          <Show when={!props.blackboard}>
          <button data-layout-id="copy" data-caption={t('复制')} title={t('复制')} aria-label={t('复制视频文件')} disabled={props.busy} onClick={props.onCopy}><Copy size={20}/></button>
          <button data-layout-id="export" data-caption={t('保存')} title={t('保存')} aria-label={t('保存视频')} disabled={props.busy} onClick={props.onExport}><Download size={20}/></button>
          </Show>
          <Show when={props.onPin}><button data-layout-id="pin" data-caption={t('贴图')} title={t('贴图')} aria-label={t('置顶')} disabled={props.busy||pinning()} onClick={() => void pinObject()}><Pin size={20}/></button></Show>
        </>} />}</Show>
      </Show>
      <Show when={isDocument()}>
        <Show when={reload()+1} keyed>{_revision => <>
        <DocumentArtifact asset={props.item.asset} layoutWidth={documentViewport().width} layoutHeight={documentViewport().height} box={documentBox()} scale={documentSize().scale} onBounds={documentMeasured}/>
        </>}</Show>
      </Show>
      <Show when={props.item.asset.kind === 'file'&&!props.blackboard}><div class="file-object"><File size={30} /><span>{props.item.asset.name}</span></div></Show>
      <Show when={props.item.asset.kind === 'text'}><Show when={props.blackboard&&isBlackboardText(props.item.asset)&&props.boardSceneId} fallback={<Show when={!props.blackboard}><TextArtifact assetId={props.item.asset.id} name={props.item.asset.name} /></Show>}><BlackboardText sceneId={props.boardSceneId!} itemId={props.item.id} assetId={props.item.asset.id} name={props.item.asset.name} busy={Boolean(props.busy)} onFlush={flush=>{textFlush=flush;return()=>{if(textFlush===flush)textFlush=undefined;};}} onError={message=>props.onError?.(message)} /></Show></Show>
      <Show when={moving()}><div class="iframe-drag-cover" /></Show>
    </div>
    <Show when={!isImage()&&!isDocument()&&!isVideo()&&!props.blackboard}><footer class="artifact-footer">
      <Show when={props.aiAvailable !== false}><button class="quiet-button" classList={{ selected: props.referenced }} onClick={props.onReference}><Link2 size={13} />{props.referenced ? t('已引用') : t('引用')}</button></Show>
      <Show when={isVideo() && props.onCopy}><button class="quiet-button" title={t("复制视频文件 (C)")} aria-label={t("复制视频文件")} disabled={props.busy} onClick={() => props.onCopy?.()}><Copy size={13} />{t("复制")}</button></Show>
      <Show when={['video', 'text'].includes(props.item.asset.kind) && props.onExport}><button class="quiet-button" disabled={props.busy} onClick={() => props.onExport?.()}><Download size={13} />{t("保存")}</button></Show>
      <span class="artifact-kind">{props.item.asset.kind.toUpperCase()}</span>
      <button class="resize-handle" aria-label={t("调整对象尺寸")} title={t("调整尺寸")} onPointerDown={e => gesture(e, true)}><Maximize2 size={12} /></button>
    </footer></Show>
  </section>;
}
