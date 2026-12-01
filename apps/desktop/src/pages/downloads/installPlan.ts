//! 记录原版本的安装单与各项结果，按后端匹配计划判断启动条件。
import { dmcCall } from "@/api/dmc";
import type { JavaRuntime, LoaderKind } from "@/api/types";

export interface JavaMatch {
  mc_version: string;
  plan: {
    required_major: number;
    target_arch: JavaRuntime["arch"];
    requires_rosetta: boolean;
    existing_match?: JavaRuntime;
    component_name?: string;
    download_source?: "mojang_runtime" | "adoptium_temurin";
  };
  rosetta: { state: "installed" | "missing" | "not_applicable"; install_command: string | null };
  installed_count: number;
}

export function matchJava(mcVersion: string, callId?: string) {
  return dmcCall<JavaMatch>("java.match", { mc_version: mcVersion }, undefined, callId);
}

export function javaStatus(match: JavaMatch) {
  if (match.plan.requires_rosetta && match.rosetta.state !== "installed") return "missing_rosetta";
  const { existing_match, required_major, target_arch } = match.plan;
  return existing_match?.major_version === required_major && existing_match.arch === target_arch ? "ready" : "missing_java";
}

export function javaLabel(match: JavaMatch) {
  return `Java ${match.plan.required_major} (${match.plan.target_arch.toUpperCase()})`;
}

export function javaDescription(match: JavaMatch) {
  const status = javaStatus(match);
  const label = javaLabel(match);
  if (status === "missing_rosetta") return `${label} · 需先安装 Rosetta 2`;
  if (status === "missing_java") return `${label} · 需安装`;
  return `${label} · ${match.plan.requires_rosetta ? "Rosetta 2 · " : ""}已就绪`;
}

export interface Companion {
  slug: string;
  name: string;
  status: "pending" | "installed" | "unavailable" | "error" | "cancelled";
  errorMessage?: string;
}

export interface InstallPlan {
  instanceId: string;
  versionName: string;
  mcVersion: string;
  loader: LoaderKind;
  loaderVersion: string;
  coreStatus: "pending" | "done" | "error" | "cancelled";
  coreDownloadedFiles: number;
  javaPlan: JavaMatch | null;
  // 尚未取得有效匹配结果时保留未知态，便于区分检测失败和确实缺少运行时。
  javaStatus: ReturnType<typeof javaStatus> | null;
  javaError?: string;
  companions: Companion[];
}

export interface InstallPlanOutcome extends InstallPlan {
  status: "ready" | "partial" | "cancelled" | "error";
  errorMessage?: string;
}

export function setMatchedJava(plan: InstallPlan, match: JavaMatch | null, error?: string) {
  plan.javaPlan = match;
  plan.javaStatus = match && javaStatus(match);
  plan.javaError = error;
}

export function completion(plan: InstallPlan): "ready" | "partial" {
  return plan.coreStatus === "done" && plan.javaStatus === "ready"
    && plan.companions.every((item) => item.status === "installed") ? "ready" : "partial";
}

export function outcomeSummary(plan: InstallPlanOutcome) {
  if (plan.status === "error") return `安装失败 · ${plan.errorMessage ?? "请重试"}`;
  if (plan.status === "ready") return `可启动 · 核心已装 · 下载 ${plan.coreDownloadedFiles} 个文件`;
  const parts = [];
  if (plan.status === "cancelled") parts.push("已取消");
  if (plan.coreStatus === "done") {
    parts.push("核心已装");
    if (plan.javaStatus === "missing_rosetta") parts.push("需先安装 Rosetta 2");
    else if (plan.javaStatus === "missing_java" && plan.javaPlan) parts.push(`缺 ${javaLabel(plan.javaPlan)}`);
    else if (!plan.javaStatus) parts.push(plan.javaError || "Java 待检测");
    const missing = plan.companions.filter((item) => item.status !== "installed").length;
    if (missing) parts.push(`${missing} 个模组待补`);
  }
  return parts.join(" · ");
}
