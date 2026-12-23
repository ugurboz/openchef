// A simplified view of Chef's routing for the landing page's quota board: the cook with the
// most room left takes the step. Chef runs on Claude here, so Claude's last `reserve` % is
// Chef's own. The real router also weighs importance and per-tool session limits.
export type Cook = 'claude' | 'codex' | 'antigravity';
export type Importance = 'routine' | 'important' | 'critical';

/** Ties go to the first in this order. */
const ORDER: readonly Cook[] = ['claude', 'codex', 'antigravity'];

export function pickCook(
  used: Record<Cook, number>,
  reserve = 20,
): { who: Cook | null; reserveHit: boolean } {
  const room = (c: Cook) => (c === 'claude' ? 100 - reserve : 100) - used[c];
  let who: Cook | null = null;
  for (const c of ORDER) {
    if (room(c) > 0 && (who === null || room(c) > room(who))) who = c;
  }
  return { who, reserveHit: used.claude >= 100 - reserve };
}
