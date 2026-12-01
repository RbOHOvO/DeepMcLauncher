//! 共用的浏览器预览内容脱敏。
export function safePreviewText(value: string) {
  return value.replace(/\bBearer\s+[^\s]+/gi, "<REDACTED:token>")
    .replace(/\b(?:sk|rk)-[\w-]{8,}\b/g, "<REDACTED:api_key>")
    .replace(/(\w+:\/\/)[^\s/]*@/g, "$1<REDACTED:proxy_auth>@")
    .replace(/(?:\/Users\/|\/home\/|[A-Za-z]:\\Users\\)[^/\\\s]+/g, "<USER_HOME>");
}

