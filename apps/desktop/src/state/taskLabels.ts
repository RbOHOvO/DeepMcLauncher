//! 将桌面任务标识转换为任务中心与关窗确认层使用的中文名称。
const LABELS: Record<string, string> = {
  "mc.install_instance": "游戏核心安装",
  "mc.change_loader": "变更加载器",
  "mc.verify_instance": "核验修复核心",
  "instance.import": "整合包导入",
  "instance.import_external_mc": "导入外部版本",
  "instance.export": "整合包导出",
  "content.install": "市场资源安装",
  "mod.install": "模组安装",
  "mod.batch_update": "批量更新模组",
  "batch_mod_update": "批量更新模组",
  "mod.install_missing_deps": "补齐缺失前置",
  "install_missing_deps": "补齐缺失前置",
  "java.install": "Java 运行时安装",
  "mc.launch": "启动准备",
  "instance.import_url": "下载并导入整合包",
  "instance.clone": "创建版本副本",
  "instance.apply_clone": "应用版本副本",
  "instance.delete": "删除版本",
  "content.import_local": "导入本地资源",
  "crash.export_bundle": "导出崩溃报告",
  "snapshot.rollback": "恢复快照",
  "saves.backup": "备份存档",
  "saves.restore": "还原存档",
  "saves.delete": "删除存档",
  "ai.send_message": "助手会话",
  "dropped_modpack_import": "整合包导入",
  "dropped_files_import": "导入本地资源",
  "apply_picked_data_root": "更改数据目录",
};

export function resolveTaskTitle({ label, task_id = "" }: { label: string; task_id?: string }): string {
  const direct = LABELS[label] ?? LABELS[task_id];
  if (direct) return direct;
  for (const [key, title] of Object.entries(LABELS)) {
    if (task_id.startsWith(`${key}_`) || task_id.startsWith(`${key}:`) || label.startsWith(`${key}_`)) {
      return title;
    }
  }
  return label;
}
