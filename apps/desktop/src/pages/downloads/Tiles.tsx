/** 核心、加载器、预装模组和来源的磁贴。 */
import type { LoaderKind } from "@/api/types";

export type CompanionSlug = "fabric-api" | "sodium" | "iris" | "embeddium" | "oculus" | "qsl";

const bundledIcons = import.meta.glob<string>("./icons/*.{png,svg,webp}", {
  eager: true,
  import: "default",
  query: "?url",
});

const loaderArt = {
  fabric: { path: "./icons/fabric.png", mark: "F" },
  neoforge: { path: "./icons/neoforge.png", mark: "N" },
  quilt: { path: "./icons/quilt.svg", mark: "Q" },
};

const companionArt: Record<CompanionSlug, { path: string; mark: string }> = {
  "fabric-api": { path: "./icons/fabric-api.png", mark: "F" },
  sodium: { path: "./icons/sodium.webp", mark: "S" },
  iris: { path: "./icons/iris.webp", mark: "I" },
  embeddium: { path: "./icons/embeddium.webp", mark: "E" },
  oculus: { path: "./icons/oculus.webp", mark: "O" },
  qsl: { path: "./icons/qsl.png", mark: "Q" },
};

function ProjectTile({ art, className, size }: {
  art: { path: string; mark: string }; className: string; size: number;
}) {
  const src = bundledIcons[art.path];
  if (src) return <img className={className} width={size} height={size} src={src} alt="" />;
  return <svg className={className} width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <rect x="2" y="2" width="20" height="20" fill="none" stroke="currentColor" strokeWidth="2" />
    <text x="12" y="17" textAnchor="middle" fontSize="14" fontWeight="700" fill="currentColor">{art.mark}</text>
  </svg>;
}

const MODRINTH_PATH = "M12.252.004a11.78 11.768 0 0 0-8.92 3.73 11 10.999 0 0 0-2.17 3.11 11.37 11.359 0 0 0-1.16 5.169c0 1.42.17 2.5.6 3.77.24.759.77 1.899 1.17 2.529a12.3 12.298 0 0 0 8.85 5.639c.44.05 2.54.07 2.76.02.2-.04.22.1-.26-1.7l-.36-1.37-1.01-.06a8.5 8.489 0 0 1-5.18-1.8 5.34 5.34 0 0 1-1.3-1.26c0-.05.34-.28.74-.5a37.572 37.545 0 0 1 2.88-1.629c.03 0 .5.45 1.06.98l1 .97 2.07-.43 2.06-.43 1.47-1.47c.8-.8 1.48-1.5 1.48-1.52 0-.09-.42-1.63-.46-1.7-.04-.06-.2-.03-1.02.18-.53.13-1.2.3-1.45.4l-.48.15-.53.53-.53.53-.93.1-.93.07-.52-.5a2.7 2.7 0 0 1-.96-1.7l-.13-.6.43-.57c.68-.9.68-.9 1.46-1.1.4-.1.65-.2.83-.33.13-.099.65-.579 1.14-1.069l.9-.9-.7-.7-.7-.7-1.95.54c-1.07.3-1.96.53-1.97.53-.03 0-2.23 2.48-2.63 2.97l-.29.35.28 1.03c.16.56.3 1.16.31 1.34l.03.3-.34.23c-.37.23-2.22 1.3-2.84 1.63-.36.2-.37.2-.44.1-.08-.1-.23-.6-.32-1.03-.18-.86-.17-2.75.02-3.73a8.84 8.839 0 0 1 7.9-6.93c.43-.03.77-.08.78-.1.06-.17.5-2.999.47-3.039-.01-.02-.1-.02-.2-.03Zm3.68.67c-.2 0-.3.1-.37.38-.06.23-.46 2.42-.46 2.52 0 .04.1.11.22.16a8.51 8.499 0 0 1 2.99 2 8.38 8.379 0 0 1 2.16 3.449 6.9 6.9 0 0 1 .4 2.8c0 1.07 0 1.27-.1 1.73a9.37 9.369 0 0 1-1.76 3.769c-.32.4-.98 1.06-1.37 1.38-.38.32-1.54 1.1-1.7 1.14-.1.03-.1.06-.07.26.03.18.64 2.56.7 2.78l.06.06a12.07 12.058 0 0 0 7.27-9.4c.13-.77.13-2.58 0-3.4a11.96 11.948 0 0 0-5.73-8.578c-.7-.42-2.05-1.06-2.25-1.06Z";
const CURSEFORGE_PATH = "M18.326 9.2145S23.2261 8.4418 24 6.1882h-7.5066V4.4H0l2.0318 2.3576V9.173s5.1267-.2665 7.1098 1.2372c2.7146 2.516-3.053 5.917-3.053 5.917L5.0995 19.6c1.5465-1.4726 4.494-3.3775 9.8983-3.2857-2.0565.65-4.1245 1.6651-5.7344 3.2857h10.9248l-1.0288-3.2726s-7.918-4.6688-.8336-7.1127z";

export function BlockTile({ type = "release", size = 28 }: { type?: string; size?: number }) {
  return <svg className="tile-ico" width={size} height={size} viewBox="0 0 8 8"
    shapeRendering="crispEdges" aria-hidden="true">
    {type === "april" ? <>
      <rect width="8" height="8" fill="#C93B2B" />
      <path fill="#A42C1E" d="M0 0h2v2H0zM6 0h2v2H6zM0 6h2v2H0zM6 6h2v2H6z" />
      <rect x="0" y="2" width="8" height="4" fill="#F4F1EA" />
      <path fill="#181715" d="M1 3h2v1H1zM1 4h1v1H1zM4 3h1v2H4zM6 3h1v2H6z" />
    </> : type === "snapshot" ? <>
      <rect width="8" height="8" fill="#C47843" /><rect x="1" y="1" width="6" height="6" fill="#A15B2E" />
      <rect x="2" y="2" width="4" height="4" fill="#4CA69A" /><rect x="3" y="3" width="2" height="2" fill="#E6CF7E" />
      <path fill="#8C4B24" d="M0 0h1v1H0zM7 0h1v1H7zM0 7h1v1H0zM7 7h1v1H7z" />
    </> : type.startsWith("old") ? <>
      <rect width="8" height="8" fill="#8C8B86" /><path fill="#A6A5A0" d="M0 0h4v3H0zM6 6h2v2H6z" />
      <path fill="#73726E" d="M5 0h3v2H5z" /><path fill="#706F6B" d="M0 4h3v3H0z" />
      <path fill="#9E9D98" d="M4 3h4v3H4z" /><path fill="#63625E" d="M3 6h3v2H3z" />
    </> : <>
      <rect width="8" height="8" fill="#845836" /><path fill="#6D4629" d="M1 4h2v2H1zM5 5h2v2H5z" />
      <path fill="#9D6C46" d="M3 6h1v1H3z" /><path fill="#5CA83E" d="M0 0h8v2H0zM5 2h2v1H5z" />
      <path fill="#4B8E31" d="M1 2h2v1H1zM4 0h3v1H4z" /><path fill="#70BE4F" d="M0 0h2v1H0z" />
    </>}
  </svg>;
}

export function LoaderTile({ loader, size = 24 }: { loader: LoaderKind; size?: number }) {
  if (loader === "vanilla") return <BlockTile size={size} />;
  if (loader === "forge") return <svg className="tile-ico" width={size} height={size} viewBox="0 0 512 512" aria-hidden="true">
    <path fill="var(--forge-ink)" d="M128.688 115.594v147.75h285v-147.75zm-111.844 20.47c17.374 47.14 54.372 80.413 94.906 93.81v-93.81zm414.375 12.31v88.657c21.457-9.083 42.92-25.257 64.374-47.374c-21.52-22.562-42.633-35.173-64.375-41.28zm-226.25 132.47c-12.15 38.536-33.897 71.5-60.595 100.47l257.844-.002c-28.705-29.016-49.952-62.054-61.5-100.468H204.97zM101.843 400v43.78h337.562V400z" />
  </svg>;
  return <ProjectTile className="tile-ico"
    size={size} art={loaderArt[loader]} />;
}

export function CompanionTile({ slug, size = 22 }: { slug: CompanionSlug; size?: number }) {
  return <ProjectTile className="tile-ico comp-ico" size={size} art={companionArt[slug]} />;
}

export function FormatTile({ kind, size = 26 }: { kind: "modrinth" | "curseforge" | "bbsmc" | "pcl"; size?: number }) {
  if (kind === "modrinth") return <svg className="tile-ico" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <path fill="#1BD96A" d={MODRINTH_PATH} />
  </svg>;
  if (kind === "curseforge") return <svg className="tile-ico" width={size} height={size} viewBox="0 0 24 24" aria-hidden="true">
    <path fill="#F16436" d={CURSEFORGE_PATH} />
  </svg>;
  if (kind === "bbsmc") return <svg className="tile-ico" width={size} height={size} viewBox="0 0 16 16" aria-hidden="true">
    <rect x="1" y="1" width="14" height="14" fill="#1C7ED6" />
    <path fill="#F5F3EE" d="M4 3.5h5.2c1.5 0 2.5.8 2.5 2.1 0 .9-.5 1.6-1.3 1.9 1 .3 1.7 1.1 1.7 2.2 0 1.5-1.1 2.5-2.8 2.5H4v-8.7Zm2 1.7v2h2.7c.6 0 1-.4 1-1s-.4-1-1-1H6Zm0 3.6v2.1h3c.7 0 1.1-.4 1.1-1.1 0-.6-.4-1-1.1-1H6Z" />
  </svg>;
  return <svg className="tile-ico" width={size} height={size} viewBox="0 0 16 16" aria-hidden="true">
    <rect x="1" y="2" width="14" height="12" fill="#2959E8" />
    <rect x="1" y="2" width="14" height="3.2" fill="#183BA8" />
    <rect x="6.5" y="7" width="3" height="4.5" fill="#F5F3EE" />
  </svg>;
}

export function SourceBadge({ source = "Modrinth" }: { source?: "Modrinth" | "CurseForge" | "BBSMC" }) {
  const kind = source === "Modrinth" ? "modrinth" : source === "BBSMC" ? "bbsmc" : "curseforge";
  return <span className="src-dot">
    <FormatTile kind={kind} size={13} />
    {source}
  </span>;
}
