//! 保存每个真实会话和每个空白作用域各自未发送的文本及图片。
import { useCallback, useSyncExternalStore, type SetStateAction } from "react";
import { sessionKey, type PendingImage, type SessionScope } from "./sessionTypes";

interface ComposerDraft {
  text: string;
  images: PendingImage[];
}

export interface ComposerSubmission {
  draft: ComposerDraft;
  accept: () => void;
}

const emptyDraft: ComposerDraft = { text: "", images: [] };
const drafts = new Map<string, ComposerDraft>();
const listeners = new Map<string, Set<() => void>>();

export function composerDraftKey(scope: SessionScope, sessionId?: string): string {
  return sessionId ? sessionKey(scope, sessionId) : `new:${sessionKey(scope, "")}`;
}

function put(key: string, draft: ComposerDraft) {
  if (draft.text || draft.images.length) drafts.set(key, draft);
  else drafts.delete(key);
  listeners.get(key)?.forEach((notify) => notify());
}

export function clearComposerDraft(key: string) {
  put(key, emptyDraft);
}

export function useComposerDraft(key: string) {
  const subscribe = useCallback((listener: () => void) => {
    const group = listeners.get(key) ?? new Set<() => void>();
    listeners.set(key, group);
    group.add(listener);
    return () => {
      group.delete(listener);
      if (!group.size) listeners.delete(key);
    };
  }, [key]);
  const get = useCallback(() => drafts.get(key) ?? emptyDraft, [key]);
  const current = useSyncExternalStore(subscribe, get);
  const setDraft = useCallback((action: SetStateAction<string>) => {
    const previous = get();
    const text = typeof action === "function" ? action(previous.text) : action;
    if (previous.text !== text) put(key, { ...previous, text });
  }, [get, key]);
  const setImages = useCallback((action: SetStateAction<PendingImage[]>) => {
    const previous = get();
    const images = typeof action === "function" ? action(previous.images) : action;
    if (previous.images !== images) put(key, { ...previous, images });
  }, [get, key]);
  const consume = useCallback(
    (submitted: ComposerDraft, text: string) => consumeComposerSubmission(key, submitted, text), [key]);
  return { current, get, setDraft, setImages, consume };
}

/** 把已提交的草稿带入刚创建的会话，后续只清理该会话已接受的内容。 */
export function moveComposerSubmission(sourceKey: string, targetKey: string, submitted: ComposerDraft, text: string) {
  const outgoing = { text: submitted.text === text ? text : "", images: submitted.images };
  consumeComposerSubmission(sourceKey, submitted, text);
  put(targetKey, outgoing);
  return { draft: outgoing, accept: () => consumeComposerSubmission(targetKey, outgoing, outgoing.text) };
}

function consumeComposerSubmission(key: string, submitted: ComposerDraft, text: string) {
  const latest = drafts.get(key) ?? emptyDraft;
  const nextText = latest.text === submitted.text && submitted.text === text ? "" : latest.text;
  const images = latest.images.filter((image) => !submitted.images.includes(image));
  if (nextText !== latest.text || images.length !== latest.images.length) {
    put(key, { text: nextText, images });
  }
}
