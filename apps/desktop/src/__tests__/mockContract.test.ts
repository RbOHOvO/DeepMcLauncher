//! 对照 Rust 命令注册表检查静态调用，并通过浏览器传输验证桌面预览数据。
import ts from "typescript";
import { describe, expect, it } from "vitest";
import { dmcCall, subscribeDmcEvents } from "@/api/dmc";
import coreCommands from "@/api/generated/core-command-schemas.json";
import aiCommands from "@/api/generated/ai-command-schemas.json";
import type { AccountList, AppConfig, CrashReport, DiskSpace, InspectionReport, InstanceRecord, LaunchHandle } from "@/api/types";
import { buildPreviewSnapshot } from "@/pages/assistant/previewFixtures";
import type { JavaMatch } from "@/pages/downloads/installPlan";
import { countActiveAnomaliesOrNull } from "@/state/ignoredDeps";
import { deferred } from "./wave1bDom";

const sources = import.meta.glob<string>("../**/*.{ts,tsx}", { eager: true, query: "?raw", import: "default" });
const entryPoints = new Set(["dmcCall", "dmcCallSession"]);

function literalCalls(path: string, source: string) {
  const file = ts.createSourceFile(path, source, ts.ScriptTarget.Latest);
  const names = new Set(entryPoints);
  for (const statement of file.statements) {
    if (!ts.isImportDeclaration(statement)) continue;
    const bindings = statement.importClause?.namedBindings;
    if (!bindings || !ts.isNamedImports(bindings)) continue;
    for (const specifier of bindings.elements) {
      if (entryPoints.has((specifier.propertyName ?? specifier.name).text)) names.add(specifier.name.text);
    }
  }
  const calls: { command: string; location: string }[] = [];
  function visit(node: ts.Node) {
    if (ts.isCallExpression(node)) {
      const callee = ts.isPropertyAccessExpression(node.expression) ? node.expression.name : node.expression;
      const [command] = node.arguments;
      if (ts.isIdentifier(callee) && names.has(callee.text) && command && ts.isStringLiteralLike(command)) {
        const { line } = file.getLineAndCharacterOfPosition(command.getStart(file));
        calls.push({ command: command.text, location: `${path}:${line + 1}` });
      }
    }
    ts.forEachChild(node, visit);
  }
  visit(file);
  return calls;
}

it("every literal desktop command is registered by Rust", () => {
  const calls = Object.entries(sources).flatMap(([path, source]) => literalCalls(path, source));
  // Confirm the scan reached production clients of both transports, including generic calls.
  const production = calls.filter(({ location }) => !location.includes("/__tests__/"));
  expect(production.map(({ command }) => command)).toEqual(expect.arrayContaining(["config.get", "artifact.read"]));
  const registered = new Set([...Object.keys(coreCommands), ...Object.keys(aiCommands)]);
  expect(calls.filter(({ command }) => !registered.has(command))).toEqual([]);
});

describe("browser preview command responses", () => {
  it("config.get exposes mirror, network and UI settings; auth.list returns the configured accounts", async () => {
    const config = await dmcCall<AppConfig>("config.get");
    const auth = await dmcCall<AccountList>("auth.list");
    const mirror = { enabled: expect.any(Boolean), priority: expect.any(Number) };
    expect(config).toMatchObject({
      schema_version: expect.any(Number), ai_enabled: expect.any(Boolean), ai_profiles: expect.any(Array),
      network: { proxy_kind: expect.any(String), max_concurrency: expect.any(Number), doh_enabled: expect.any(Boolean) },
      mirrors: { mojang: mirror, bmclapi: mirror, priority_order: expect.arrayContaining(["mojang", "bmclapi"]) },
      ui: { theme: expect.any(String), accent: expect.any(String), reduce_motion: expect.any(Boolean) },
    });
    expect(auth.accounts.length).toBeGreaterThan(0);
    for (const account of auth.accounts) {
      expect(account).toMatchObject({
        id: expect.any(String), uuid: expect.any(String), username: expect.any(String), updated_at: expect.any(String),
      });
      expect(["offline", "microsoft", "yggdrasil"]).toContain(account.kind);
    }
    expect(auth.accounts).toEqual(config.accounts);
    expect(auth.default_account_id).toBe(config.default_account_id);
    expect(auth.accounts.map(({ id }) => id)).toContain(auth.default_account_id);
    expect(auth.microsoft_auth).toMatchObject({ configured: expect.any(Boolean), source: expect.any(String) });
  });

  it("instance.list includes version metadata, revision and launch settings for every row", async () => {
    const instances = await dmcCall<InstanceRecord[]>("instance.list");
    expect(instances.length).toBeGreaterThan(0);
    for (const instance of instances) {
      expect(instance).toMatchObject({
        schema_version: expect.any(Number), id: expect.any(String), name: expect.any(String),
        starred: expect.any(Boolean), mutation_rev: expect.any(Number),
        game: { mc_version: expect.any(String), loader: expect.any(String), loader_version: expect.any(String) },
        runtime: { java_mode: expect.any(String), max_memory_mb: expect.any(Number), extra_jvm_args: expect.any(Array) },
        hooks: { pre_launch: expect.any(String), post_exit: expect.any(String) }, stats: { play_time_sec: expect.any(Number) },
      });
    }
  });

  it("system.disk_space reports mount points and byte counts", async () => {
    const space = await dmcCall<DiskSpace>("system.disk_space");
    expect(space).toMatchObject({ app_dir: expect.any(String), data_root: expect.any(String), trash_bytes: expect.any(Number) });
    expect(space.disks.length).toBeGreaterThan(0);
    for (const disk of space.disks) {
      expect(disk).toMatchObject({
        name: expect.any(String), mount_point: expect.any(String), total_bytes: expect.any(Number), available_bytes: expect.any(Number),
      });
      expect(disk.available_bytes).toBeGreaterThanOrEqual(0);
      expect(disk.total_bytes).toBeGreaterThanOrEqual(disk.available_bytes);
    }
  });

  it.each([
    ["1.18.2", 17, "x86_64", true],
    ["1.21.4", 21, "arm64", false],
  ] as const)("java.match selects the preview host target for %s", async (version, major, arch, rosetta) => {
    const match = await dmcCall<JavaMatch>("java.match", { mc_version: version });
    expect(match).toMatchObject({
      mc_version: version, installed_count: expect.any(Number), rosetta: { state: "installed" },
      plan: { required_major: major, target_arch: arch, requires_rosetta: rosetta },
    });
  });

  it("java.install respects an explicit Mojang component and arch and makes the runtime discoverable", async () => {
    const request = { major_version: 17, component: "java-runtime-beta", arch: "x86_64" };
    const receipt = await dmcCall("java.install", request);
    const runtime = {
      path: expect.stringContaining(request.component), major_version: 17, arch: "x86_64",
      vendor: expect.any(String), full_version: expect.any(String), managed_by_dmc: true,
    };
    expect(receipt).toMatchObject({
      source: "mojang_runtime", arch: request.arch, major_version: request.major_version,
      java_path: expect.stringContaining(request.component), install_dir: expect.any(String), runtime,
    });
    expect(await dmcCall("java.list")).toEqual(expect.arrayContaining([expect.objectContaining(runtime)]));
    await expect(dmcCall("java.install", { ...request, component: "java-runtime-delta" }))
      .rejects.toMatchObject({ code: "INVALID_PARAMS" });
  });

  it("crash.analyze supplies an actionable missing-dependency finding", async () => {
    const report = await dmcCall<CrashReport>("crash.analyze", { instance_id: "03" });
    expect(report).toMatchObject({ summary_zh: expect.stringMatching(/\S/), suspect_mods: expect.any(Array) });
    const finding = report.findings.find(({ rule_id }) => rule_id === "missing_dependency");
    expect(finding?.suggested_actions).toContainEqual(expect.objectContaining({ kind: "install_missing_dependency" }));
    for (const item of report.findings) {
      expect(item).toMatchObject({
        title: expect.any(String), summary_zh: expect.any(String), detail_zh: expect.any(String), evidence: expect.any(Array),
      });
      for (const action of item.suggested_actions) {
        expect(action).toMatchObject({ kind: expect.stringMatching(/\S/), label_zh: expect.stringMatching(/\S/) });
      }
    }
  });

  it("auth.prepare_yggdrasil_injector reports a usable artifact receipt", async () => {
    expect(await dmcCall("auth.prepare_yggdrasil_injector")).toMatchObject({
      path: expect.stringMatching(/\.jar$/), version: expect.stringMatching(/\S/),
      sha256: expect.stringMatching(/^[0-9a-f]{64}$/i), already_present: expect.any(Boolean),
    });
  });

  it.each(["01", "02"])("jar.inspect agrees with the home mod list and assistant context for %s", async (id) => {
    const instances = await dmcCall<InstanceRecord[]>("instance.list");
    const mods = await dmcCall<{ enabled: boolean }[]>("mod.list", { instance_id: id });
    const { anomalies, summary } = await dmcCall<InspectionReport>("jar.inspect", { instance_id: id });
    const homeErrors = countActiveAnomaliesOrNull(anomalies, []);
    expect(homeErrors).toBe(id === "01" ? 1 : 0);
    expect(summary).toMatchObject({
      outer_jar_count: mods.length, active_mod_count: mods.filter((m) => m.enabled).length,
      error_count: homeErrors, unknown_count: expect.any(Number),
    });
    const context = buildPreviewSnapshot({ kind: "instance", instance_id: id }, instances);
    expect(context.instance_overview?.inspection.summary).toMatchObject({
      ...summary, disabled_count: mods.filter((m) => !m.enabled).length,
    });
  });
});

it("preview snapshots track an active run and an in-flight install through settlement", async () => {
  const [{ id: instance_id }] = await dmcCall<InstanceRecord[]>("instance.list");
  const { run_id } = await dmcCall<LaunchHandle>("mc.launch", { instance_id });
  expect(await dmcCall("mc.list_active_runs")).toContainEqual(expect.objectContaining({
    run_id, instance_id, state: "STARTING", is_clone: false,
  }));
  await dmcCall("mc.stop", { run_id });
  expect(await dmcCall("mc.list_active_runs")).not.toContainEqual(expect.objectContaining({ run_id }));
  const started = deferred<void>();
  const unlisten = await subscribeDmcEvents((event) => {
    if (event.topic === "task.progress_batch" && event.payload.tasks.some((task) =>
      task.label === "mc.install_instance" && task.instance_id === instance_id && task.status === "running")) {
      started.resolve();
    }
  });
  try {
    const installation = dmcCall("mc.install_instance", { instance_id });
    await Promise.race([started.promise, installation]);
    expect(await dmcCall("tasks.list_active")).toMatchObject({
      tasks: [expect.objectContaining({ label: "mc.install_instance", instance_id, status: "running" })],
      installing_instances: [instance_id],
    });
    await installation;
    expect(await dmcCall("tasks.list_active")).toEqual({ tasks: [], installing_instances: [] });
  } finally {
    unlisten();
  }
});

it("preview opens only existing sessions when asked and provides undo status without reopening", async () => {
  const scope = { kind: "global" };
  const { session_id } = await dmcCall<{ session_id: string }>("ai.session_open", { scope, create_if_missing: true });
  const existing = { scope, session_id };
  expect(await dmcCall("ai.undo_status", existing)).toEqual({ latest_turn_snapshot_ref: null, can_undo: false });
  await dmcCall("ai.session_delete", existing);
  await expect(dmcCall("ai.session_open", { ...existing, create_if_missing: false })).rejects.toMatchObject({ code: "NOT_FOUND" });
  await expect(dmcCall("ai.undo_status", existing)).rejects.toMatchObject({ code: "NOT_FOUND" });
});
