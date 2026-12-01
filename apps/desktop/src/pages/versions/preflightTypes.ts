//! Offline preflight v1 request, diagnostics and evidence returned by core.
import type { GameSpec } from "@/api/types";

export type PreflightParams =
  | { instance_id: string; clone_id?: never; run_id?: string }
  | { clone_id: string; instance_id?: never; run_id?: string };

export interface PreflightFinding {
  code: string;
  severity: "error" | "warning" | "advisory";
  confidence: "confirmed" | "possible";
  subjects: string[];
  action_hint_zh: string;
  evidence: {
    source_kind: "instance_config" | "jar" | "run_log" | "version_manifest" | "loader_patch";
    relative_path: string;
    declared_version?: string;
    first_line: number | null;
    last_line: number | null;
  }[];
}

export interface PreflightReport {
  schema_version: 1;
  target: { instance_id: string; clone_id: string | null; mutation_rev: number; config_fingerprint: string };
  game: GameSpec;
  java: {
    required_major: number | null;
    selected_major: number | null;
    selected_arch: string | null;
    source: string;
    rosetta: "not_applicable" | "installed" | "missing" | "unknown";
  };
  heap: {
    xms_mib: number | null; xmx_mib: number | null; host_mib: number | null;
    active_collectors: string[]; coverage: string[];
  };
  findings: PreflightFinding[];
  log_groups: {
    kind: string; signature: string; count: number; sources: string[]; first_line: number;
    last_line: number; sample: string; cause_chain?: string[]; frames?: string[]; mixin_context?: string[];
  }[];
  coverage: { partial: boolean; skipped_checks: string[]; omitted_group_count: number };
}
