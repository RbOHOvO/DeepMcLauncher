//! Delay loading indicators so cache hits and short requests never flash a spinner.
import { useEffect, useState } from "react";

export function useDelayedLoading(loading: boolean, key?: string | null): boolean {
  const [slow, setSlow] = useState(false);
  useEffect(() => {
    if (!loading) { setSlow(false); return; }
    const timer = window.setTimeout(() => setSlow(true), 180);
    return () => window.clearTimeout(timer);
  }, [loading, key]);
  return loading && slow;
}
