//! 将筛选结果映射为独立记忆化的行，仅传递每行需要的选择与更新状态。
import { memo } from "react";
import type { InstalledMod, ModUpdateItem } from "./modFiles";
import { ModRow, type ModRowProps } from "./ModListParts";

export interface IndexedMod {
  item: InstalledMod;
  baseFile: string;
  searchText: string;
}

interface ResourceModRowsProps {
  instanceId: string;
  visible: IndexedMod[];
  expanded: string | null;
  selected: Set<string>;
  updateByFile: Map<string, ModUpdateItem>;
  manualSet: Set<string>;
  updatingFiles: Set<string>;
  onCheck: ModRowProps["onCheck"];
  onToggleExpand: ModRowProps["onToggleExpand"];
  onToggleEnabled: ModRowProps["onToggleEnabled"];
  onUpdate: ModRowProps["onUpdate"];
  onRemove: ModRowProps["onRemove"];
}

export const ResourceModRows = memo(function ResourceModRows({
  instanceId, visible, expanded, selected, updateByFile, manualSet, updatingFiles,
  onCheck, onToggleExpand, onToggleEnabled, onUpdate, onRemove,
}: ResourceModRowsProps) {
  return visible.map(({ item, baseFile }) => (
    <ModRow
      key={item.file_name}
      instanceId={instanceId}
      item={item}
      baseFile={baseFile}
      isOpen={expanded === item.file_name}
      isPicked={selected.has(item.file_name)}
      updateItem={updateByFile.get(item.file_name)}
      needsManualUpdate={manualSet.has(item.file_name)}
      updating={updatingFiles.has(item.file_name)}
      onCheck={onCheck}
      onToggleExpand={onToggleExpand}
      onToggleEnabled={onToggleEnabled}
      onUpdate={onUpdate}
      onRemove={onRemove}
    />
  ));
});
