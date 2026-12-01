//! Share one retryable import between speculative loading and rendering.
import { createElement, lazy, useState, type ComponentType } from "react";

export function preloadable<P extends object>(loader: () => Promise<{ default: ComponentType<P> }>) {
  let loaded: ComponentType<P> | undefined;
  let pending: ReturnType<typeof loader> | undefined;

  function load() {
    pending ??= loader().then((module) => {
      loaded = module.default;
      return module;
    }).catch((error: unknown) => {
      pending = undefined;
      throw error;
    });
    return pending;
  }

  function Component(props: P) {
    // Pin the type across parent renders, including a cold mount under Suspense.
    const [View] = useState<ComponentType<P>>(() => loaded ?? lazy(load));
    return createElement(View, props);
  }

  function preload() {
    // Speculative failures stay silent. A visit or another intent can retry.
    return load().then(() => undefined, () => undefined);
  }

  return { Component, preload };
}

/** Pointer and keyboard navigation share the same speculative work. */
export function preloadOnIntent(preload?: () => void) {
  return { onPointerEnter: preload, onFocus: preload };
}
