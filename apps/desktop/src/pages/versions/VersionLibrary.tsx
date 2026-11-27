/** 版本目录的检索、图标与速选入口（对齐锁定稿，去除多余按钮）。 */
import { useState } from "react";
import { instanceNumber } from "@/components/HomePoster";
import { useAppStore } from "@/state/store";
import { VersionIcon } from "./VersionIcon";

export function VersionLibrary() {
  const { state, navigate, setSelectedInstanceId } = useAppStore();
  const [search, setSearch] = useState("");
  const query = search.trim().toLowerCase();
  const cards = state.instances.map((item, index) => ({ item, number: instanceNumber(item, index) }))
    .filter(({ item, number }) => [item.name, item.game.loader, item.group, item.game.mc_version, item.id, number]
      .some((part) => part.toLowerCase().includes(query)))
    .sort((a, b) => Number(b.item.starred) - Number(a.item.starred));

  return <aside className="side" aria-label="版本库">
    <input type="search" aria-label="搜索版本" placeholder="搜索版本名称、编号或分组"
      value={search} onChange={(event) => setSearch(event.target.value)} />
    <button type="button" className="btn wide" onClick={() => navigate("downloads")}>+ 安装新版本</button>
    <div className="scroll fillcol version-catalog">
      {cards.map(({ item, number }) => {
        const runs = state.runningInstances.filter((run) => run.instance_id === item.id);
        const current = item.id === state.selectedInstanceId;
        return <button type="button" key={item.id} className={`catalog-entry${current ? " sel" : ""}`}
          aria-pressed={current} onClick={() => setSelectedInstanceId(item.id)}>
          <VersionIcon instance={item} size={36} />
          <span className="version-caption">
            <b>
              <span className="ver-id-tag">{number}</span>
              <span>{item.name}</span>
              {item.starred && <span className="v-fav-star" aria-label="已收藏"> ★</span>}
            </b>
            <small className="mono">
              {item.game.mc_version} <span className="badge">{item.game.loader}</span>
              {runs.length > 0 && <span className="good">　<i className="dot" />{runs.some((run) =>
                run.state === "RUNNING") ? "运行中" : "正在启动"}</span>}
            </small>
          </span>
        </button>;
      })}
      {state.initialized && !cards.length && <p className="blank">{state.instances.length ? "没有找到匹配的版本" : "版本库为空"}</p>}
    </div>
  </aside>;
}
