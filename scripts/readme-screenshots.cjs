// Regenerates the README screenshots from the browser mock.
// Start the UI with `npm run dev`, then run: node scripts/readme-screenshots.cjs
// Needs Playwright with Chromium (npm i -D playwright && npx playwright install chromium).
const { chromium } = require('playwright');
const OUT = process.argv[2] ?? 'docs/screenshots/readme';
const URL = process.env.URL ?? 'http://localhost:5173';
const W = 1440, H = 900;
(async () => {
  const b = await chromium.launch();
  const p = await b.newPage({ viewport: { width: W, height: H }, deviceScaleFactor: 2 });
  const shot = async (name, opts = {}) => { await p.waitForTimeout(400); await p.screenshot({ path: `${OUT}/${name}.png`, ...opts }); console.log('saved', name); };
  const send = async (t) => { const box = p.locator('textarea'); await box.fill(t); await box.press('Enter'); };
  await p.goto(URL); await p.waitForTimeout(1000);

  // 1. Orchestrator with sub-threads
  await p.click('text=+ New'); await p.waitForTimeout(300);
  await send('Compare two caching strategies for our API. Split it into sub-threads.');
  await p.waitForTimeout(9000);
  await p.click('[title="Show sub-threads"]'); await p.waitForTimeout(300);
  // open the Thought process on the last reply
  const tp = p.locator('text=▸ Thought process');
  if (await tp.count()) await tp.last().click();
  await shot('chat-subthreads');

  // 2. Inspector: thread view
  await p.click('button:has-text("Inspect") >> nth=0'); await p.waitForTimeout(800);
  await shot('inspector-thread');
  // scroll inspector body to turns
  await p.locator('.insp-body').evaluate(e => e.scrollTop = 620);
  await shot('inspector-thread-timeline');

  // 3. Request view
  await p.click('[role=tab]:has-text("Request")'); await p.waitForTimeout(600);
  await p.locator('.insp-body').evaluate(e => e.scrollTop = 0);
  await shot('inspector-request');
  await p.click('text=Show the full HTTP request'); await p.waitForTimeout(800);
  await p.locator('text=Show the full HTTP request').scrollIntoViewIfNeeded();
  await p.locator('.insp-body').evaluate((e) => { const el = [...e.querySelectorAll('pre')].find(n => n.textContent.includes('"method"')); if (el) e.scrollTop = el.getBoundingClientRect().top - e.getBoundingClientRect().top + e.scrollTop - 150; });
  await shot('inspector-http');

  // 4. Between threads
  await p.click('[role=tab]:has-text("Between threads")'); await p.waitForTimeout(600);
  await shot('inspector-between-threads');
  await p.click('[aria-label="Close the inspector"]');

  // 5. MCP approval
  await p.click('text=+ New'); await p.waitForTimeout(300);
  await send("What's the weather in Lisbon this week?");
  await p.waitForSelector('text=Allow once', { timeout: 15000 });
  await shot('mcp-approval', { clip: { x: 0, y: 0, width: W, height: 470 } });
  await p.click('text=Allow once'); await p.waitForTimeout(5000);
  await shot('mcp-tool-call', { clip: { x: 0, y: 0, width: W, height: 470 } });

  // 6. Skills menu
  await p.click('text=+ New'); await p.waitForTimeout(300);
  await p.locator('textarea').fill('/'); await p.locator('textarea').type('r'); await p.waitForTimeout(600);
  await shot('skills-menu');
  await p.locator('textarea').fill('');

  // 7. Settings
  await p.click('text=Settings'); await p.waitForTimeout(800);
  await shot('settings');
  await b.close();
})();
