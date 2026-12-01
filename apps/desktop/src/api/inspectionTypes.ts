/** 模组体检和前置修复计划的协议字段，保留后端诊断所需的嵌套位置。 */
import type { LoaderKind } from "./types";

export interface InspectionModLocation {
  mod_id: string;
  version: string;
  source: { file_name: string; nested_entries: string[] } | null;
  is_virtual: boolean;
}

export type InspectionAnomaly =
  | { kind: "CORRUPTED_JAR"; source: { file_name: string; nested_entries: string[] }; reason: string }
  | { kind: "WRONG_LOADER"; source: { file_name: string; nested_entries: string[] }; detected: LoaderKind; expected: LoaderKind }
  | { kind: "DUPLICATE_MOD_ID"; mod_id: string; sources: InspectionModLocation[] }
  | {
    kind: "MISSING_DEPENDENCY";
    target_mod_id: string;
    is_virtual_env: boolean;
    required_by: InspectionModLocation[];
    required_ranges: string[];
    intersected_range?: unknown;
    alternatives?: string[];
  }
  | {
    kind: "VERSION_MISMATCH";
    target_mod_id: string;
    required_by: InspectionModLocation;
    required_range: string;
    found: InspectionModLocation[];
    hint: string;
  }
  | {
    kind: "CONFLICT";
    declared_by: InspectionModLocation;
    target_mod_id: string;
    range: string;
    found: InspectionModLocation[];
  }
  | { kind: "ORDERING_CYCLE"; cycle: InspectionModLocation[] };

export interface InspectionReport {
  anomalies: InspectionAnomaly[];
  summary: {
    outer_jar_count: number;
    active_mod_count: number;
    error_count: number;
    unknown_count: number;
    disabled_count?: number;
  };
}

export interface MissingDepCandidate {
  slug: string;
  mod_ids: string[];
  version: {
    id: string;
    project_id: string;
    version_number: string;
    [key: string]: unknown;
  };
}

export interface ResolvedMissingDep {
  mod_id: string;
  required_range: unknown;
  candidate: MissingDepCandidate;
  file: {
    filename: string;
    url: string;
    primary: boolean;
    size: number;
    hashes: Record<string, string>;
    [key: string]: unknown;
  };
}

export interface AmbiguousMissingDep {
  mod_id: string;
  reason: string;
  candidates?: MissingDepCandidate[];
  alternatives?: string[];
}

export interface MissingDepResolutionPlan {
  ready_to_install: ResolvedMissingDep[];
  ambiguous_or_unverified: AmbiguousMissingDep[];
  skipped_virtual: string[];
}
