//! 随版本与本机 Java 列表复查匹配，仅允许当前请求更新规格表和安装单。
import { useEffect, useMemo, useRef, useState } from "react";
import { cancelDmcCall, toDmcError } from "@/api/dmc";
import type { JavaRuntime } from "@/api/types";
import { matchJava, type JavaMatch } from "./installPlan";
import { updateOutcomeJava } from "./installTracker";

export function useInstallJavaMatch(game: string, java: JavaRuntime[], busy: boolean, instanceId?: string) {
  const [revision, setRevision] = useState(0);
  const request = useMemo(() => ({ game, java, busy, instanceId, revision }), [game, java, busy, instanceId, revision]);
  const token = useRef<string | null>(null);
  const [response, setResponse] = useState<{ request: typeof request; match: JavaMatch | null; error?: string }>();

  useEffect(() => {
    if (!request.game || request.busy) return;
    const callId = `java_match_${crypto.randomUUID()}`;
    token.current = callId;
    let pending = true;
    function finish(match: JavaMatch | null, error?: string) {
      pending = false;
      if (callId !== token.current) return;
      if (request.instanceId) updateOutcomeJava(request.instanceId, match, error);
      setResponse({ request, match, error });
    }
    void matchJava(request.game, callId).then(
      (match) => finish(match),
      (failure: unknown) => finish(null, `Java 检测失败 · ${toDmcError(failure).message}`),
    );
    return () => {
      token.current = null;
      if (pending) void cancelDmcCall(callId).catch(() => false);
    };
  }, [request]);

  const current = response?.request === request ? response : undefined;
  return { match: current?.match, error: current?.error, loading: !current, retry: () => setRevision((n) => n + 1) };
}
