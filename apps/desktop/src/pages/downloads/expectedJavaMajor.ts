//! Estimate the Java major shown while the backend resolves the exact runtime.
export function expectedJavaMajor(mcVersion: string): number {
  const weekly = /^(\d{2})w(\d{2})[a-z]?$/.exec(mcVersion);
  if (weekly) {
    const year = Number(weekly[1]);
    const week = Number(weekly[2]);
    if (year >= 26) return 25;
    if (year === 25 || (year === 24 && week >= 14)) return 21;
    if (year >= 22 || (year === 21 && week >= 37)) return 17;
    if (year === 21 && week >= 19) return 16;
    return 8;
  }

  const release = /^(\d+)\.(\d+)(?:\.(\d+))?(?=$|[- ])/.exec(mcVersion);
  if (!release) return 8;
  const major = Number(release[1]);
  const minor = Number(release[2]);
  const patch = Number(release[3] ?? 0);
  if (major >= 26) return 25;
  if (major !== 1) return 8;
  if (minor >= 21 || (minor === 20 && patch >= 5)) return 21;
  if (minor >= 18) return 17;
  if (minor === 17) return 16;
  return 8;
}
