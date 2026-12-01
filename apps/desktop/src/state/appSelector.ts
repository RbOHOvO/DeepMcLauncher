//! Provider-local reducer snapshots and subscriptions for the desktop UI.
import { createContext, useContext, useLayoutEffect, useMemo, useRef, useSyncExternalStore } from "react";
import { appReducer, initialState, type Action } from "./reducer";
import type { CoreAppState } from "./types";

export function createAppStateStore() {
  let state = initialState;
  const listeners = new Set<() => void>();
  return {
    getState: () => state,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    dispatch(action: Action) {
      const next = appReducer(state, action);
      if (next === state) return;
      state = next;
      for (const listener of listeners) listener();
    },
  };
}

export const AppStateContext = createContext<ReturnType<typeof createAppStateStore> | null>(null);

/** Shallow comparison for records of selected fields. */
export function shallowEqual<T extends object>(a: T, b: T): boolean {
  if (Object.is(a, b)) return true;
  const proto = Object.getPrototypeOf(a);
  if (proto !== Object.getPrototypeOf(b) || (proto !== Object.prototype && proto !== null && !Array.isArray(a))) return false;
  const keys = Object.keys(a) as (keyof T)[];
  return keys.length === Object.keys(b).length
    && keys.every((key) => Object.hasOwn(b, key) && Object.is(a[key], b[key]));
}

export function useAppSelector<T>(
  select: (state: CoreAppState) => T,
  equal: (a: T, b: T) => boolean = Object.is,
): T {
  const store = useContext(AppStateContext);
  if (!store) throw new Error("AppProvider 尚未挂载。");
  const committed = useRef<{ value: T } | null>(null);
  // Each render's selector owns its cache, including selectors that close over props.
  const getSnapshot = useMemo(() => {
    let previous: CoreAppState | undefined;
    let value: T;
    return () => {
      const state = store.getState();
      if (state !== previous) {
        const next = select(state);
        if (previous) value = equal(value, next) ? value : next;
        else value = committed.current && equal(committed.current.value, next) ? committed.current.value : next;
        previous = state;
      }
      return value;
    };
  }, [store, select, equal]);
  const value = useSyncExternalStore(store.subscribe, getSnapshot, getSnapshot);
  useLayoutEffect(() => { committed.current = { value }; }, [value]);
  return value;
}
