/** 将消息中的 Markdown 解析为文本和 React 元素。 */
import { Fragment, memo, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { copyToClipboard } from "../assistantMenus";

type Block =
  | { kind: "heading"; level: 1 | 2 | 3 | 4; text: string }
  | { kind: "code"; lang: string; code: string }
  | { kind: "quote"; lines: string[] }
  | { kind: "list"; ordered: boolean; items: { text: string; checked?: boolean }[] }
  | { kind: "table"; headers: string[]; rows: string[][] }
  | { kind: "hr" }
  | { kind: "paragraph"; lines: string[] };

const INLINE_RE = /(`[^`\n]+`|\*\*[^*\n]+\*\*|~~[^~\n]+~~|\*[^*\n]+\*|\[[^\]\n]+\]\((https?:\/\/[^\s)]+)\))/g;

function renderInline(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  let last = 0;
  let key = 0;
  for (const match of text.matchAll(INLINE_RE)) {
    const idx = match.index ?? 0;
    if (idx > last) out.push(<Fragment key={key++}>{text.slice(last, idx)}</Fragment>);
    const token = match[0];
    if (token.startsWith("`")) {
      out.push(<code key={key++} className="md-code">{token.slice(1, -1)}</code>);
    } else if (token.startsWith("**")) {
      out.push(<strong key={key++}>{renderInline(token.slice(2, -2))}</strong>);
    } else if (token.startsWith("~~")) {
      out.push(<del key={key++}>{renderInline(token.slice(2, -2))}</del>);
    } else if (token.startsWith("*")) {
      out.push(<em key={key++}>{renderInline(token.slice(1, -1))}</em>);
    } else if (token.startsWith("[")) {
      const sep = token.indexOf("](");
      const label = token.slice(1, sep);
      const href = match[2];
      out.push(<a key={key++} className="md-link" href={href} target="_blank" rel="noreferrer">{label}</a>);
    }
    last = idx + token.length;
  }
  if (last < text.length) out.push(<Fragment key={key++}>{text.slice(last)}</Fragment>);
  return out;
}

function splitTableRow(line: string): string[] {
  return line.trim().replace(/^\|/, "").replace(/\|$/, "").split("|").map((cell) => cell.trim());
}

function isTableSep(line: string): boolean {
  return /^\|?\s*:?-{2,}:?\s*(\|\s*:?-{2,}:?\s*)+\|?$/.test(line.trim());
}

const FENCE_OPEN_RE = /^(`{3,})([^`]*)$/;
const HR_RE = /^(?:---|\*\*\*|___)\s*$/;
const HEADING_RE = /^(#{1,4})\s+(.+)$/;
const QUOTE_RE = /^\s*>\s?/;
const UL_ITEM_RE = /^\s*[-*•]\s+(?:\[([ xX])\](?:\s+|$))?(.*)$/;
const OL_ITEM_RE = /^\s*\d+[.)]\s+(.*)$/;

function startsBlock(lines: string[], idx: number): boolean {
  const line = lines[idx];
  const trimmed = line.trim();
  return FENCE_OPEN_RE.test(trimmed)
    || HR_RE.test(trimmed)
    || HEADING_RE.test(trimmed)
    || QUOTE_RE.test(line)
    || UL_ITEM_RE.test(line)
    || OL_ITEM_RE.test(line)
    || (line.includes("|") && idx + 1 < lines.length && isTableSep(lines[idx + 1]));
}

function parseBlocks(source: string): Block[] {
  const lines = source.replace(/\r\n?/g, "\n").split("\n");
  const blocks: Block[] = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    const trimmed = line.trim();
    if (!trimmed) { i++; continue; }

    const fence = FENCE_OPEN_RE.exec(trimmed);
    if (fence) {
      const closeRe = new RegExp(`^\`{${fence[1].length},}\\s*$`);
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !closeRe.test(lines[i].trim())) {
        codeLines.push(lines[i++]);
      }
      if (i < lines.length) i++;
      blocks.push({ kind: "code", lang: fence[2].trim() || "text", code: codeLines.join("\n") });
      continue;
    }

    if (HR_RE.test(trimmed)) {
      blocks.push({ kind: "hr" });
      i++;
      continue;
    }

    const heading = HEADING_RE.exec(trimmed);
    if (heading) {
      blocks.push({ kind: "heading", level: heading[1].length as 1 | 2 | 3 | 4, text: heading[2].trim() });
      i++;
      continue;
    }

    if (line.includes("|") && i + 1 < lines.length && isTableSep(lines[i + 1])) {
      const headers = splitTableRow(line);
      const rows: string[][] = [];
      i += 2;
      while (i < lines.length && lines[i].trim() && lines[i].includes("|")) {
        rows.push(splitTableRow(lines[i++]));
      }
      blocks.push({ kind: "table", headers, rows });
      continue;
    }

    if (QUOTE_RE.test(line)) {
      const qLines: string[] = [];
      while (i < lines.length && QUOTE_RE.test(lines[i])) {
        qLines.push(lines[i++].replace(QUOTE_RE, ""));
      }
      blocks.push({ kind: "quote", lines: qLines });
      continue;
    }

    const ulMatch = UL_ITEM_RE.exec(line);
    const olMatch = !ulMatch ? OL_ITEM_RE.exec(line) : null;
    if (ulMatch || olMatch) {
      const ordered = Boolean(olMatch);
      const items: { text: string; checked?: boolean }[] = [];
      while (i < lines.length) {
        const cur = lines[i];
        const m = ordered ? OL_ITEM_RE.exec(cur) : UL_ITEM_RE.exec(cur);
        if (!m) break;
        if (ordered) items.push({ text: m[1] });
        else items.push({ text: m[2], checked: m[1] ? m[1].toLowerCase() === "x" : undefined });
        i++;
      }
      blocks.push({ kind: "list", ordered, items });
      continue;
    }

    // 段落兜底：始终至少消费当前行，确保循环严格前进而永不死循环。
    const pLines: string[] = [lines[i++]];
    while (i < lines.length && lines[i].trim() && !startsBlock(lines, i)) {
      pLines.push(lines[i++]);
    }
    blocks.push({ kind: "paragraph", lines: pLines });
  }
  return blocks;
}

function CodeBlock({ lang, code }: { lang: string; code: string }) {
  const [copied, setCopied] = useState(false);
  const timerRef = useRef<number | null>(null);
  useEffect(() => () => {
    if (timerRef.current !== null) window.clearTimeout(timerRef.current);
  }, []);
  return <div className="md-pre">
    <div className="md-pre-head">
      <span className="mono">{lang}</span>
      <button type="button" className="md-copy-btn" onClick={async () => {
        if (await copyToClipboard(code)) {
          setCopied(true);
          if (timerRef.current !== null) window.clearTimeout(timerRef.current);
          timerRef.current = window.setTimeout(() => {
            timerRef.current = null;
            setCopied(false);
          }, 1400);
        }
      }}>{copied ? "已复制" : "复制"}</button>
    </div>
    <pre><code>{code}</code></pre>
  </div>;
}

export const MarkdownView = memo(function MarkdownView({ text }: { text: string }) {
  const blocks = useMemo(() => parseBlocks(text), [text]);
  return <div className="a-md">
    {blocks.map((block, idx) => {
      switch (block.kind) {
        case "heading": {
          const Tag = (`h${Math.min(block.level + 1, 5)}`) as "h2" | "h3" | "h4" | "h5";
          return <Tag key={idx} className={`md-h md-h${block.level}`}>{renderInline(block.text)}</Tag>;
        }
        case "code":
          return <CodeBlock key={idx} lang={block.lang} code={block.code} />;
        case "quote":
          return <blockquote key={idx} className="md-quote">
            {block.lines.map((l, j) => <p key={j}>{renderInline(l)}</p>)}
          </blockquote>;
        case "list": {
          const ListTag = block.ordered ? "ol" : "ul";
          return <ListTag key={idx} className="md-list">
            {block.items.map((item, j) => (
              <li key={j} className={item.checked !== undefined ? "md-task" : undefined}>
                {item.checked !== undefined && (
                  <span className={`md-check${item.checked ? " done" : ""}`} aria-hidden="true">
                    {item.checked ? "✓" : ""}
                  </span>
                )}
                <span>{renderInline(item.text)}</span>
              </li>
            ))}
          </ListTag>;
        }
        case "table":
          return <div key={idx} className="md-table-wrap">
            <table className="md-table">
              <thead>
                <tr>{block.headers.map((h, j) => <th key={j}>{renderInline(h)}</th>)}</tr>
              </thead>
              <tbody>
                {block.rows.map((row, r) => (
                  <tr key={r}>{row.map((cell, c) => <td key={c}>{renderInline(cell)}</td>)}</tr>
                ))}
              </tbody>
            </table>
          </div>;
        case "hr":
          return <hr key={idx} className="md-hr" />;
        case "paragraph":
          return <p key={idx}>{block.lines.map((l, j) => (
            <Fragment key={j}>{j > 0 && <br />}{renderInline(l)}</Fragment>
          ))}</p>;
      }
    })}
  </div>;
});
