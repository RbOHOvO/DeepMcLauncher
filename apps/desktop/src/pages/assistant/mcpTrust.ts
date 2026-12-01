/** 编辑草稿与已保存服务共用探测文案，点击前即可区分网络请求与本地进程启动。 */
import type { McpTransport } from "./pluginTypes";

export function probeLabel(kind: McpTransport["kind"]) {
  return kind === "stdio" ? "启动本地程序并检测" : "测试连接";
}

export const LOCAL_PROGRAM_NOTICE =
  "只启动你信任的程序。启动器仅传入必要的系统环境变量和你显式配置的变量。外部进程可使用当前用户的文件权限，不受启动器文件沙箱限制。";
export const READ_ONLY_NOTICE =
  "规划模式参考工具自报的只读标记。该声明不能限制外部进程的实际行为。";
