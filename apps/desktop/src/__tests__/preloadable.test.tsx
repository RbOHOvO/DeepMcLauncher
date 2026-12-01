//! Exercise the first synchronous commit, an overlapping cold visit, and a failed speculative import.
import { act, Suspense, useEffect, useState } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { preloadable } from "@/components/preloadable";

let root: Root;
let host: HTMLDivElement;

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  host = document.createElement("div");
  root = createRoot(host);
});

afterEach(() => {
  act(() => root.unmount());
  vi.unstubAllGlobals();
});

it("renders a preloaded panel in the first synchronous commit without rendering its fallback", async () => {
  const load = vi.fn(async () => ({ default: ({ title }: { title: string }) => <h2>{title}</h2> }));
  const { preload, Component } = preloadable(load);
  await Promise.all([preload(), preload()]);
  const Fallback = vi.fn(() => <p>Loading</p>);
  act(() => root.render(<Suspense fallback={<Fallback />}><Component title="Settings" /></Suspense>));
  expect(host.textContent).toBe("Settings");
  expect(Fallback).not.toHaveBeenCalled();
  expect(load).toHaveBeenCalledTimes(1);
});

it("shares the cold mount's request and retains draft state through resolution and subsequent renders", async () => {
  const mounted = vi.fn();
  const unmounted = vi.fn();
  function Editor({ title }: { title: string }) {
    const [draft, setDraft] = useState("");
    useEffect(() => { mounted(); return () => { unmounted(); }; }, []);
    return <button onClick={() => setDraft("edited")}>{title} {draft}</button>;
  }
  let resolve!: (module: { default: typeof Editor }) => void;
  const load = vi.fn(() => new Promise<{ default: typeof Editor }>((done) => { resolve = done; }));
  const { Component, preload } = preloadable(load);
  const render = (title: string) => root.render(<>
    <input aria-label="Page draft" />
    <Suspense fallback="Loading"><Component title={title} /></Suspense>
  </>);

  act(() => render("Before"));
  expect(host.textContent).toBe("Loading");
  const input = host.querySelector("input")!;
  input.value = "in progress";
  const pending = preload();
  await act(async () => { resolve({ default: Editor }); await pending; });
  const button = host.querySelector("button")!;
  act(() => button.click());
  await preload();
  act(() => render("After"));
  expect(host.querySelector("input")).toBe(input);
  expect(input.value).toBe("in progress");
  expect(host.querySelector("button")).toBe(button);
  expect(button.textContent).toBe("After edited");
  expect(mounted).toHaveBeenCalledTimes(1);
  expect(unmounted).not.toHaveBeenCalled();
  expect(load).toHaveBeenCalledTimes(1);
});

it("retries on a first visit after a speculative import fails", async () => {
  const load = vi.fn(async () => ({ default: () => <p>Ready</p> }))
    .mockRejectedValueOnce(new Error("transient"));
  const { Component, preload } = preloadable(load);
  await preload();
  await act(async () => root.render(<Suspense fallback="Loading"><Component /></Suspense>));
  expect(host.textContent).toBe("Ready");
  expect(load).toHaveBeenCalledTimes(2);
});
