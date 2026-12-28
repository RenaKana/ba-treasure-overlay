import { build } from 'vite';
import { readFileSync, readdirSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { resolve } from 'node:path';

const root = fileURLToPath(new URL('../', import.meta.url));
await build({ root });
const assets = resolve(root, 'dist/assets');
const workers = readdirSync(assets).filter(name => /^solver\.worker-.*\.js$/.test(name));
if (workers.length !== 1) throw new Error('Expected one desktop worker');
const code = readFileSync(resolve(assets, workers[0]), 'utf8');
if (!code.includes('/exact-odds/exact_odds_bg.wasm') || code.includes('wasm_solver_bg.wasm')) {
  throw new Error('Unexpected desktop probability engine');
}
