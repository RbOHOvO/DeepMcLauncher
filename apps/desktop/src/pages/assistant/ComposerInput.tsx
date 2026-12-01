/** 管理输入草稿、文件引用、斜杠补全和发送控制。 */
import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { AiProfileSafeView } from "@/api/types";
import { useContextMenu } from "@/components/ContextMenu";
import { aiWorkspaceFilesKey, fetchCached, useCachedQuery } from "@/state/dataCache";
import { useLauncherPrefs } from "@/state/launcherPrefs";
import { isImeEvent } from "@/utils/ime";
import { buildComposerMenu } from "./assistantMenus";
import {
  ImageAttachStrip, ImagePickerButton, MAX_ATTACH_IMAGES, preparePendingImageFile,
} from "./ImageAttachBar";
import { slashMenu } from "./slashCommands";
import { usePresets } from "./presetActions";
import { ModePicker } from "./ModePicker";
import { ModelPicker } from "./ModelPicker";
import { listWorkspaceFiles } from "./sessionActions";
import type { HarnessMode, PendingImage, ReasoningEffort, SessionScope } from "./sessionTypes";

type PopupItem = { key: string; title: string; subtitle: string; insert: string };

export function ComposerInput({
  scope, profiles, modelId, draft, images = [], mode, effort, running, cancelling, canSend, canCompact, focusSignal,
  onSelectModel, onConfigure, onMode, onEffort, onCompact, onCancel, onDraft, onImagesChange, onToast, onSubmit,
}: {
  scope: SessionScope;
  profiles: AiProfileSafeView[];
  modelId?: string;
  draft: string;
  images?: PendingImage[];
  mode: HarnessMode;
  effort: ReasoningEffort;
  running: boolean;
  cancelling: boolean;
  canSend: boolean;
  canCompact: boolean;
  focusSignal?: number;
  onSelectModel: (profileId: string) => void;
  onConfigure: () => void;
  onMode: (mode: HarnessMode) => void;
  onEffort: (effort: ReasoningEffort) => void;
  onCompact: () => void;
  onCancel: () => void;
  onDraft: (value: string) => void;
  onImagesChange?: (images: PendingImage[]) => void;
  onToast: (msg: string) => void;
  onSubmit: (value: string) => void;
}) {
  const { data: catalog } = usePresets();
  const { openMenu } = useContextMenu();
  const { sendKey } = useLauncherPrefs();
  const textareaRef = useRef<HTMLTextAreaElement>(null);
  const [cursor, setCursor] = useState(0);
  const [activeIndex, setActiveIndex] = useState(0);
  const [dragging, setDragging] = useState(false);
  const loadBaseFiles = useCallback(() => listWorkspaceFiles(scope, ""), [scope]);
  const baseFilesQ = useCachedQuery<string[]>(
    scope.kind === "instance" ? aiWorkspaceFilesKey(scope, "") : null,
    loadBaseFiles,
  );
  const scopeKey = scope.kind === "instance" ? scope.instance_id : "";
  const [remoteState, setRemoteState] = useState<{ scopeKey: string; query: string; files: string[] } | null>(null);
  const [dismissed, setDismissed] = useState(false);

  const prefix = draft.slice(0, cursor);
  const slashToken = /^\/([a-z0-9_-]*)$/i.exec(prefix.trimStart())?.[1];
  const atToken = slashToken === undefined ? /(?:^|\s)@([^\s@]*)$/.exec(prefix)?.[1] : undefined;

  const localFiles = useMemo(() => {
    if (atToken === undefined || scope.kind !== "instance") return [];
    const base = baseFilesQ.data ?? [];
    if (!atToken) return base.slice(0, 12);
    const low = atToken.toLowerCase();
    return base.filter((f) => f.toLowerCase().includes(low)).slice(0, 12);
  }, [atToken, baseFilesQ.data, scope.kind]);

  useEffect(() => {
    const el = textareaRef.current;
    if (!el) return;
    el.style.height = "auto";
    el.style.height = `${Math.min(156, Math.max(54, el.scrollHeight))}px`;
  }, [draft]);

  useEffect(() => {
    if (focusSignal) textareaRef.current?.focus();
  }, [focusSignal]);

  useEffect(() => {
    if (scope.kind !== "instance" || !atToken) {
      setRemoteState(null);
      return;
    }
    setRemoteState(null);
    let alive = true;
    const timer = window.setTimeout(() => {
      void fetchCached(aiWorkspaceFilesKey(scope, atToken), () => listWorkspaceFiles(scope, atToken)).then((list) => {
        if (alive) setRemoteState({ scopeKey, query: atToken, files: list.slice(0, 12) });
      }).catch(() => { if (alive) setRemoteState(null); });
    }, 80);
    return () => { alive = false; window.clearTimeout(timer); };
  }, [scope, scopeKey, atToken]);

  const matchedRemote = remoteState && remoteState.scopeKey === scopeKey && remoteState.query === atToken
    ? remoteState.files : [];
  const files = atToken && matchedRemote.length > 0 ? matchedRemote : localFiles;

  const popupItems = useMemo<PopupItem[]>(() => {
    if (dismissed) return [];
    if (slashToken !== undefined) {
      const q = slashToken.toLowerCase();
      return slashMenu(catalog?.presets)
        .filter((item) => item.cmd.slice(1).toLowerCase().includes(q) || item.desc.toLowerCase().includes(q))
        .map((item) => ({ key: item.cmd, title: item.label, subtitle: item.desc, insert: `${item.cmd} ` }));
    }
    if (atToken !== undefined && files.length > 0) {
      return files.map((file) => ({
        key: `file:${file}`, title: `@${file}`, subtitle: "引用文件", insert: `@${file} `,
      }));
    }
    return [];
  }, [atToken, dismissed, files, catalog, slashToken]);

  useEffect(() => { setActiveIndex(0); }, [popupItems.length, slashToken, atToken]);

  function insertTrigger(token: "/" | "@") {
    const next = token === "/" ? "/" : `${draft}${draft && !draft.endsWith(" ") ? " " : ""}@`;
    setDismissed(false);
    onDraft(next);
    requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(next.length, next.length);
      setCursor(next.length);
    });
  }

  const remainingImages = Math.max(0, MAX_ATTACH_IMAGES - images.length);
  const hasPayload = Boolean(draft.trim() || images.length > 0);

  function addPendingImages(incoming: PendingImage[]) {
    if (!onImagesChange || incoming.length === 0) return;
    const room = Math.max(0, MAX_ATTACH_IMAGES - images.length);
    if (room === 0) {
      onToast(`单条消息最多附带 ${MAX_ATTACH_IMAGES} 张图片`);
      return;
    }
    onImagesChange([...images, ...incoming.slice(0, room)]);
  }

  async function ingestImageFiles(files: File[]) {
    if (!onImagesChange || files.length === 0) return;
    const room = Math.max(0, MAX_ATTACH_IMAGES - images.length);
    if (room === 0) {
      onToast(`单条消息最多附带 ${MAX_ATTACH_IMAGES} 张图片`);
      return;
    }
    const prepared: PendingImage[] = [];
    for (const file of files.slice(0, room)) {
      try {
        prepared.push(await preparePendingImageFile(file));
      } catch (err) {
        onToast(err instanceof Error ? err.message : "图片处理失败");
      }
    }
    if (prepared.length > 0) addPendingImages(prepared);
  }

  function submitDraft() {
    if (!canSend || !hasPayload) return;
    onSubmit(draft);
  }

  function applyChoice(item: PopupItem) {
    let next = draft;
    let pos = cursor;
    if (slashToken !== undefined) {
      next = `${item.insert}${draft.slice(cursor)}`;
      pos = item.insert.length;
    } else if (atToken !== undefined) {
      const start = cursor - atToken.length - 1;
      next = `${draft.slice(0, start)}${item.insert}${draft.slice(cursor)}`;
      pos = Math.min(next.length, start + item.insert.length);
    }
    onDraft(next);
    setDismissed(true);
    requestAnimationFrame(() => {
      const el = textareaRef.current;
      if (!el) return;
      el.focus();
      el.setSelectionRange(pos, pos);
      setCursor(pos);
    });
  }

  return <div className="a-composer-wrap">
    {popupItems.length > 0 && <div className="a-ac-popup" role="listbox" aria-label={slashToken !== undefined ? "命令补全" : "文件补全"}>
      <div className="a-ac-head">
        <span>{slashToken !== undefined ? "命令" : "版本文件"}</span>
        <span className="mono">Tab/Enter · Esc</span>
      </div>
      {popupItems.map((item, idx) => (
        <button key={item.key} type="button" role="option" aria-selected={idx === activeIndex}
          className={`a-ac-item${idx === activeIndex ? " sel" : ""}`}
          onMouseDown={(e) => { e.preventDefault(); applyChoice(item); }}>
          <code>{item.title}</code>
          <span>{item.subtitle}</span>
        </button>
      ))}
    </div>}

    <form className={`a-composer-card${dragging ? " is-dragging" : ""}`}
      onDragOver={(e) => {
        if (!onImagesChange) return;
        if (Array.from(e.dataTransfer.items).some((it) => it.kind === "file" && it.type.startsWith("image/"))) {
          e.preventDefault();
          setDragging(true);
        }
      }}
      onDragLeave={() => setDragging(false)}
      onDrop={(e) => {
        setDragging(false);
        if (!onImagesChange) return;
        const dropped = Array.from(e.dataTransfer.files).filter((f) => f.type.startsWith("image/"));
        if (dropped.length > 0) {
          e.preventDefault();
          void ingestImageFiles(dropped);
        }
      }}
      onSubmit={(e) => { e.preventDefault(); submitDraft(); }}>
      {onImagesChange && (
        <ImageAttachStrip items={images}
          onRemove={(id) => onImagesChange(images.filter((item) => item.id !== id))} />
      )}
      <textarea ref={textareaRef} className="a-composer-input" aria-label="输入消息" rows={2}
        onPaste={(e) => {
          if (!onImagesChange) return;
          const pasted = Array.from(e.clipboardData?.items ?? [])
            .filter((item) => item.kind === "file" && item.type.startsWith("image/"))
            .map((item) => item.getAsFile())
            .filter((file): file is File => Boolean(file));
          if (pasted.length > 0) {
            e.preventDefault();
            void ingestImageFiles(pasted);
          }
        }}
        onContextMenu={(event) => {
          const el = event.currentTarget;
          openMenu(event, buildComposerMenu({
            textarea: el, draft, hasInstanceScope: scope.kind === "instance", onDraft, onToast,
            onInsertToken: (t) => insertTrigger(t === "/" ? "/" : "@"),
          }));
        }}
        placeholder={running
          ? "运行中，输入后将排队发送…"
          : sendKey === "mod_enter"
            ? "输入问题或粘贴截图…（⌘/Ctrl+Enter 发送）"
            : "输入问题或粘贴截图…（/ 命令，@ 文件）"}
        value={draft}
        onChange={(e) => {
          setDismissed(false);
          onDraft(e.currentTarget.value);
          setCursor(e.currentTarget.selectionStart ?? e.currentTarget.value.length);
        }}
        onClick={(e) => setCursor(e.currentTarget.selectionStart ?? draft.length)}
        onKeyUp={(e) => setCursor(e.currentTarget.selectionStart ?? draft.length)}
        onKeyDown={(e) => {
          if (isImeEvent(e)) return;
          if (popupItems.length > 0) {
            if (e.key === "ArrowDown") { e.preventDefault(); setActiveIndex((i) => (i + 1) % popupItems.length); return; }
            if (e.key === "ArrowUp") { e.preventDefault(); setActiveIndex((i) => (i - 1 + popupItems.length) % popupItems.length); return; }
            const item = popupItems[activeIndex] ?? popupItems[0];
            const completePreset = catalog?.presets.some((p) => p.enabled && "/" + p.cmd === item.key)
              && draft.trim().toLowerCase() === item.key.toLowerCase();
            if (e.key === "Tab" || (e.key === "Enter" && !e.shiftKey && !completePreset
              && (atToken !== undefined || draft.trim() === `/${slashToken}`))) {
              e.preventDefault();
              applyChoice(item);
              return;
            }
            if (e.key === "Escape") { e.preventDefault(); setDismissed(true); return; }
          }
          const wantsSend = sendKey === "mod_enter"
            ? e.key === "Enter" && (e.metaKey || e.ctrlKey)
            : e.key === "Enter" && !e.shiftKey;
          if (wantsSend) {
            e.preventDefault();
            submitDraft();
          }
        }} />

      <div className="a-composer-bar">
        <div className="a-composer-left">
          <ModePicker value={mode} disabled={running} onChange={onMode} />
          {onImagesChange && (
            <ImagePickerButton scope={scope} disabled={!canSend} remaining={remainingImages}
              onAdd={addPendingImages} onToast={onToast} />
          )}
          {scope.kind === "instance" && (
            <button type="button" className="a-chip-act mono" title="引用版本文件"
              onClick={() => insertTrigger("@")}>@ 文件</button>
          )}
          {canCompact && (
            <button type="button" className="a-chip-act" disabled={running || !canSend}
              title="压缩较早对话历史" onClick={onCompact}>压缩</button>
          )}
        </div>

        <div className="a-composer-right">
          <ModelPicker profiles={profiles} value={modelId} effort={effort} disabled={running}
            onChange={onSelectModel} onEffort={onEffort} onConfigure={onConfigure} />
          {running && (
            <button type="button" className="btn danger a-send-btn" disabled={cancelling} onClick={onCancel}>
              {cancelling ? "停止中…" : "停止"}
            </button>
          )}
          <button type="submit" className="cta a-send-btn" disabled={!canSend || !hasPayload}>
            {running ? "排队" : "发送"}
          </button>
        </div>
      </div>
    </form>
  </div>;
}
