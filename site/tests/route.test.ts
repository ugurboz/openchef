// Who cooks the next step in the landing page's quota board: the cook with the most room,
// where Claude's last 20 % is Chef's reserve.
import { test } from 'node:test';
import assert from 'node:assert/strict';
import { pickCook } from '../src/lib/route.ts';

test('Claude in the reserve hands the step to the cook with the most room', () => {
  assert.deepEqual(pickCook({ claude: 93, codex: 31, antigravity: 18 }), { who: 'antigravity', reserveHit: true });
});

test('the most room wins even when Claude has some left', () => {
  assert.deepEqual(pickCook({ claude: 40, codex: 31, antigravity: 18 }), { who: 'antigravity', reserveHit: false });
});

test('Claude takes it when it has the most room', () => {
  assert.deepEqual(pickCook({ claude: 10, codex: 50, antigravity: 50 }), { who: 'claude', reserveHit: false });
});

test('nobody cooks when every subscription is out', () => {
  assert.deepEqual(pickCook({ claude: 80, codex: 100, antigravity: 100 }), { who: null, reserveHit: true });
});

test('a tie goes to claude, then codex, then antigravity', () => {
  assert.equal(pickCook({ claude: 0, codex: 20, antigravity: 20 }).who, 'claude');
  assert.equal(pickCook({ claude: 90, codex: 20, antigravity: 20 }).who, 'codex');
});
