//! Bind discovered roles and their selected ID to the exact login identity.
import { useState } from "react";
import type { SkinProfileOption } from "./accountHelpers";

function identity(server: string, username: string): string {
  let normalized = server.trim();
  try { normalized = new URL(normalized).href.replace(/\/+$/, ""); } catch { /* URL is still being edited */ }
  return JSON.stringify([normalized, username.trim()]);
}

export function useYggdrasilRoles() {
  const [discovery, setDiscovery] = useState<{ key: string; profiles: SkinProfileOption[]; selected: string }>();

  function selectFor(server: string, username: string) {
    return discovery?.key === identity(server, username) ? discovery.selected : null;
  }

  return {
    profiles: discovery?.profiles ?? [],
    selected: discovery?.selected ?? "",
    selectFor,
    select: (selected: string) => setDiscovery((current) => current && { ...current, selected }),
    clear: () => setDiscovery(undefined),
    record: (server: string, username: string, profiles: SkinProfileOption[]) => {
      setDiscovery({ key: identity(server, username), profiles, selected: profiles[0].id });
    },
  };
}
