/** 展示当前版本的绑定状态和可选账号，在名册上方提供失效绑定的恢复入口。 */
import type { AccountRecord } from "@/api/types";
import { accountChannelSub, accountKindZh, type ResolvedAccounts } from "./accountHelpers";
import { PixelFace } from "./PixelFace";

interface Props {
  accounts: AccountRecord[];
  resolved: ResolvedAccounts;
  instanceName?: string;
  busy: boolean;
  onSelect: (account: AccountRecord) => void;
  onRestore: () => void;
}

export function AccountRoster({ accounts, resolved, instanceName, busy, onSelect, onRestore }: Props) {
  const { active, overrideAccount, status } = resolved;
  return (
    <>
      {status === "bound_missing" && (
        <div className="acc-override-note">
          <p role="status">当前版本原绑定的账号已被移除，请重新选择账号，或恢复使用全局默认账号。</p>
          <button type="button" className="btn acc-mini-btn" disabled={busy} onClick={onRestore}>
            恢复默认账号
          </button>
        </div>
      )}
      {overrideAccount && instanceName && <p className="acc-override-note">
        当前版本「{instanceName}」绑定了专属账号 <b>{overrideAccount.username}</b>，在此切换将同步解除绑定。
      </p>}

      {accounts.length > 0 ? <div className="acc-list">
        {accounts.map((entry) => {
          const selected = entry.id === active?.id;
          return <button type="button" key={entry.id} disabled={busy}
            className={`acc-item${selected ? " sel" : ""}`} aria-pressed={selected}
            onClick={() => onSelect(entry)}>
            <PixelFace identity={entry.uuid} skinUrl={entry.skin_url} />
            <span className="acc-item-meta">
              <b>{entry.username}</b>
              <small>{accountChannelSub(entry)}</small>
            </span>
            <span className="acc-tag">{accountKindZh(entry.kind)}</span>
          </button>;
        })}
      </div> : <p className="acc-empty-tip">尚未添加游戏账号，请在下方快速登录或创建离线角色。</p>}
    </>
  );
}
