// Render the actual overlay, not just the probability ranking helper.
import assert from 'node:assert/strict';
import test from 'node:test';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { createServer } from 'vite';

test('the current provisional solve keeps its toggle and ties; stale numbers are never emphasized', async () => {
  const vite = await createServer({
    configFile: false, logLevel: 'error', esbuild: { jsx: 'automatic' },
    server: { middlewareMode: true, hmr: false, watch: null },
    optimizeDeps: { noDiscovery: true },
  });
  try {
    const { OverlayView } = await vite.ssrLoadModule('/src/desktop/ProbabilityView.tsx');
    const cells = Array(45).fill('unknown');
    const observed = [...cells];
    for (const i of [5, 14, 23, 32]) cells[i] = 'completed';
    observed[23] = observed[26] = 'uncertain';
    const probabilities = Array(45).fill(.2);
    probabilities[14] = probabilities[26] = 1;
    probabilities[24] = probabilities[25] = .769;
    const tentative = [{ item_index: 1, x: 5, y: 0, width: 1, height: 4 }];
    const review = { cells: observed, placed: [], tentative, rejected: [23], unread: [26], input: { cells } };
    const render = (precision, emphasize, overrides = {}) => renderToStaticMarkup(createElement(OverlayView, {
      overlay: { visible: true, precision, emphasize_best: emphasize, cells, probabilities,
        inferred_placements: [], review, ...overrides },
    }));
    const strong = render('reference', true);
    assert.match(strong, /ba-overlay-grid is-reference/);
    assert.match(strong, /ba-inference-layer is-tentative/);
    assert.equal(strong.match(/is-best is-emphasized/g)?.length, 2);
    assert.equal(strong.match(/76\.9%/g)?.length, 2);
    assert.doesNotMatch(strong, /100\.0%/);
    const light = render('reference', false);
    assert.equal(light.match(/is-best/g)?.length, 2);
    assert.doesNotMatch(light, /is-emphasized/);
    assert.doesNotMatch(render('updating', true), /is-best|is-emphasized/);
    assert.doesNotMatch(render('', true, { probabilities: [] }), /is-best/);
    assert.doesNotMatch(render('reference', true, { visible: false }), /is-best/);
    const confirmed = render('exact', true, { review: undefined });
    assert.match(confirmed, /is-best is-emphasized/);
    assert.doesNotMatch(confirmed, /is-reference|is-tentative/);
  } finally {
    await vite.close();
  }
});
