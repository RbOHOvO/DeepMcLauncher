//! Render a manifest entry independently of the installation form and other selections.
import { memo } from "react";
import { prewarmLoadersForGame } from "@/state/prewarm";
import { CORE_FILTERS, CORE_NOTES, expectedJavaMajor, type CoreFilter } from "./dlMeta";
import { BlockTile } from "./Tiles";

export interface ManifestEntry { id: string; type: string; releaseTime: string }

interface Props {
  entry: ManifestEntry;
  kind: CoreFilter;
  latest: boolean;
  busy: boolean;
  selected: boolean;
  paused: boolean;
  choose: (entry: ManifestEntry) => void;
}

export const CoreManifestRow = memo(function CoreManifestRow({
  entry, kind, latest, busy, selected, paused, choose,
}: Props) {
  const note = CORE_NOTES[entry.id]
    ?? `${CORE_FILTERS.find((item) => item.id === kind)?.label ?? ""} · ${entry.releaseTime.slice(0, 10)}`;
  const warm = () => { if (!paused) prewarmLoadersForGame(entry.id); };
  return <button disabled={busy} className={`flat core-row ${selected ? "sel" : ""}`}
    onClick={() => choose(entry)} onMouseEnter={warm} onFocus={warm} aria-pressed={selected}>
    <BlockTile type={kind} size={28} />
    <span className="core-row-id"><b>{entry.id}</b></span>
    <span className="core-note">{note}</span>
    <span className="core-row-tags">
      {latest && <span className="core-badge">最新</span>}
      <span className="core-java">Java {expectedJavaMajor(entry.id)}</span>
    </span>
  </button>;
});
