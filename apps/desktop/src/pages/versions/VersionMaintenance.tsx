//! 版本维护入口只操作已保存的配置；与设置表单共用操作锁，防止保存期间启动另一次写入。
import { LoaderChangeCard, ExportPackPanel } from "./chunks";
import { preloadOnIntent } from "@/components/preloadable";
import { memo, type Dispatch, type SetStateAction } from "react";
import { dmcCall, openInstanceSubdir } from "@/api/dmc";
import type { CreateShortcutResult, InstanceRecord, InstanceSubdirKind, VerifyInstanceResult } from "@/api/types";
import { useAppActions } from "@/state/store";
import type { useOperation } from "./operations";
import type { SettingsActionPanel } from "./SettingsTab";
import { DIR_TILES, MAINTENANCE_ICONS } from "./versionMaintenanceIcons";

interface MaintenanceProps {
  instance: InstanceRecord;
  locked: boolean;
  dirty: boolean;
  activePanel: SettingsActionPanel;
  setActivePanel: Dispatch<SetStateAction<SettingsActionPanel>>;
  setScript: (script: string) => void;
  run: ReturnType<typeof useOperation>["run"];
}

export const VersionMaintenance = memo(function VersionMaintenance({
  instance, locked, dirty, activePanel, setActivePanel, setScript, run,
}: MaintenanceProps) {
  const { pushToast, refreshAll } = useAppActions();
  const loaderName = instance.game.loader === "vanilla"
    ? "原版 Vanilla"
    : `${instance.game.loader.toUpperCase()} ${instance.game.loader_version}`;
  const loaderAction = instance.game.loader === "vanilla" ? "补装加载器" : "更改加载器";

  function open(kind: InstanceSubdirKind) {
    void run("正在打开文件夹…", async () => {
      await openInstanceSubdir(instance.id, kind);
    });
  }

  function repairCore() {
    void run("正在核验并修复核心文件…", async () => {
      const result = await dmcCall<VerifyInstanceResult>("mc.verify_instance", {
        instance_id: instance.id,
        download_assets: true,
      });
      const message = result.repaired_files > 0
        ? `已修复 ${result.repaired_files} 个缺损核心文件（Java ${result.required_java_major}）`
        : "核心文件完整，无需修复";
      pushToast({ tone: "success", message });
    });
  }

  function createShortcut() {
    void run("等待桌面 L3 审批…", async () => {
      const result = await dmcCall<CreateShortcutResult>("instance.create_shortcut", { instance_id: instance.id });
      pushToast({ tone: "success", message: `已创建桌面快捷方式：${result.shortcut_path}` });
    });
  }

  function previewScript() {
    void run("正在生成启动脚本…", async () => {
      const result = await dmcCall<{ script: string }>("mc.export_script", { instance_id: instance.id });
      setScript(result.script);
    });
  }

  function deleteVersion() {
    void run("等待桌面 L3 审批…", async () => {
      await dmcCall("instance.delete", { instance_id: instance.id });
      pushToast({ message: `已删除版本「${instance.name}」`, tone: "success" });
      await refreshAll();
    });
  }

  return (
    <div className="v-params-col">
      <div className="v-params-kicker">快捷打开文件夹与日常维护</div>
      <div className="v-dir-block">
        <div className="bar"><span>快捷打开文件夹</span><small className="micro">当前版本目录</small></div>
        <div className="v-dir-grid">
          {DIR_TILES.map(([kind, label, icon]) => <button type="button" className="v-dir-tile" key={kind}
            disabled={locked} onClick={() => open(kind)}>
            <span>{icon}</span><span>{label}</span>
          </button>)}
        </div>
      </div>
      <div className="settingrow"><div>模组加载器<small className="mono">{instance.game.mc_version} · {loaderName}</small></div>
        <button type="button" className={`btn${activePanel === "loader" ? " pri" : ""}`} disabled={locked}
          {...preloadOnIntent(LoaderChangeCard.preload)}
          onClick={() => setActivePanel((cur) => (cur === "loader" ? null : "loader"))}>
          {activePanel === "loader" ? "收起加载器" : loaderAction}
        </button>
      </div>
      <div className="v-maint-block">
        <div className="bar"><span>日常维护工具</span><small className="micro">打包 · 校验 · 快捷入口</small></div>
        <div className="v-maint-grid">
          <button type="button" className={`v-maint-btn${activePanel === "export" ? " sel" : ""}`}
            disabled={locked} title="打包为 .mrpack 或 MCBBS / PCL .zip 分享"
            {...preloadOnIntent(ExportPackPanel.preload)}
            onClick={() => setActivePanel((cur) => (cur === "export" ? null : "export"))}>
            {MAINTENANCE_ICONS.export}
            <span>{activePanel === "export" ? "收起导出" : "导出整合包"}</span>
          </button>
          <button type="button" className="v-maint-btn" disabled={locked}
            title="检查客户端 JAR、依赖库与资源索引，缺损自动补齐"
            onClick={repairCore}>
            {MAINTENANCE_ICONS.repair}
            <span>核验并修复核心</span>
          </button>
          <button type="button" className="v-maint-btn" disabled={locked}
            title="在系统桌面创建一键直启当前版本的快捷入口"
            onClick={createShortcut}>
            {MAINTENANCE_ICONS.shortcut}
            <span>创建桌面快捷方式</span>
          </button>
          <button type="button" className="v-maint-btn" disabled={locked || dirty}
            title={dirty ? "保存设置后可预览" : "生成当前版本的命令行预览"}
            onClick={previewScript}>
            {MAINTENANCE_ICONS.script}
            <span>预览启动脚本</span>
          </button>
        </div>
      </div>
      <div className="settingrow v-row-last"><div>删除此版本<small>移除该版本目录与配置（需二次确认）</small></div>
        <button type="button" className="btn danger" disabled={locked} onClick={deleteVersion}>删除此版本</button>
      </div>
    </div>
  );
});
