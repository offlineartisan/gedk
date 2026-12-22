// Native-size reference images for the three canvas pages. No server or network.
const { chromium } = require('playwright-core');
const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { pathToFileURL } = require('node:url');
const canvas = require('./project/canvas.json');
const check = process.argv.includes('--check');
const preview = file => path.join(__dirname, 'previews', file.replace('.dc.html', '.png'));

function inspect() {
  const root = document.querySelector('x-dc > :last-child');
  const { width, height } = root.getBoundingClientRect();
  const errors = [];
  const labels = [];
  const ctx = document.createElement('canvas').getContext('2d');
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT);
  for (let node; (node = walker.nextNode());) {
    const label = node.textContent.trim();
    if (!label || node.parentElement.closest('style,title,desc,[data-segment-mask]')) continue;
    const range = document.createRange();
    range.selectNodeContents(node);
    let r = range.getBoundingClientRect();
    if (!r.width) continue;
    const font = getComputedStyle(node.parentElement);
    // Dot matrix fonts reserve much more vertical space than the illuminated
    // pixels. Measure the glyphs against their actual baseline for a single line.
    if (range.getClientRects().length === 1 && !(node.parentElement instanceof SVGElement)) {
      ctx.font = font.fontWeight + ' ' + font.fontSize + ' ' + font.fontFamily;
      const m = ctx.measureText(label);
      const base = r.top + m.fontBoundingBoxAscent;
      r = new DOMRect(r.left, base - m.actualBoundingBoxAscent, r.width,
                      m.actualBoundingBoxAscent + m.actualBoundingBoxDescent);
    }
    if (parseFloat(font.fontSize) < 7.9) errors.push('small ' + label);
    for (let parent = node.parentElement; parent; parent = parent.parentElement) {
      const style = getComputedStyle(parent);
      if (style.overflow === 'visible' && parent !== root) continue;
      const b = parent.getBoundingClientRect();
      if (r.left < b.left - 1 || r.top < b.top - 1 || r.right > b.right + 1 || r.bottom > b.bottom + 1) {
        errors.push('clipped ' + label);
        break;
      }
    }
    labels.push({ label, r });
  }
  const buttons = [...root.querySelectorAll('button')].map(el => ({
    label: el.getAttribute('aria-label') || el.textContent.trim(), r: el.getBoundingClientRect()
  }));
  for (const {label, r} of buttons) {
    if (Math.min(r.width, r.height) < 15.99) errors.push('small button ' + label);
    if (r.left < -1 || r.top < -1 || r.right > width + 1 || r.bottom > height + 1)
      errors.push('outside ' + label);
  }
  for (const group of [labels, buttons]) {
    group.forEach(({label, r}, i) => {
      for (const {label: other, r: b} of group.slice(i + 1)) {
        if (Math.min(r.right, b.right) - Math.max(r.left, b.left) > 2 &&
            Math.min(r.bottom, b.bottom) - Math.max(r.top, b.top) > 3)
          errors.push('overlap ' + label + '/' + other);
      }
    });
  }
  return {width, height, errors: [...new Set(errors)], labels: labels.length,
          fonts: [...document.fonts].filter(f => f.status === 'loaded').length};
}

async function checkGallery(page) {
  const gallery = pathToFileURL(path.join(__dirname, 'index.html')).href;
  const fits = () => document.documentElement.scrollWidth <= window.innerWidth;
  for (const width of [1280, 360]) {
    await page.setViewportSize({width, height: 900});
    await page.goto(gallery);
    const seen = new Set();
    for (const {id} of canvas.pages) {
      await page.selectOption('#format', id);
      for (const product of await page.locator('[data-product]').all()) {
        await product.click();
        for (const maker of await page.locator('[data-maker]:visible').all()) {
          await maker.click();
          const [file, w, h, alt, png] = await page.evaluate(async () => {
            const panel = document.querySelector('#panel');
            // Styles hidden in this format have not loaded an image yet.
            await Promise.all([...document.images].filter(img => img.getAttribute('src')).map(img => img.decode()));
            const board = document.querySelector('#board').href.split('/').pop();
            return [board, panel.naturalWidth, panel.naturalHeight, panel.alt,
                    document.querySelector('#png').href === panel.src && panel.src.endsWith(board.replace('.dc.html', '.png'))];
          });
          assert.equal(canvas.boards[file].page, id);
          assert.deepEqual([w, h], [canvas.boards[file].w, canvas.boards[file].h]);
          assert.ok(alt && png && await page.evaluate(fits), file);
          seen.add(file);
        }
      }
    }
    assert.deepEqual(seen, new Set(canvas.order));
    await page.reload();
    assert.ok(page.url().endsWith('#paper-block/calltime/windows'));
    for (const scale of [100, 125, 150, 200]) {
      await page.selectOption('#zoom', scale + '%');
      assert.equal(await page.locator('#panel').evaluate(el => el.clientWidth), Math.round(canvas.boards['paper-block-calltime-windows.dc.html'].w * scale / 100));
      assert.ok(await page.evaluate(fits));
    }
  }
}

async function main() {
  // 15 studies, 60 plugin windows, 60 Live bodies and 30 desktop windows on each of three platforms.
  const perPage = {studies: 15, window: 60, live: 60, linux: 30, macos: 30, windows: 30};
  assert.equal(Object.keys(canvas.boards).length, 225);
  assert.deepEqual(new Set(canvas.order), new Set(Object.keys(canvas.boards)));
  assert.equal(canvas.order.length, 225);
  assert.deepEqual(canvas.pages.map(p => p.id), Object.keys(perPage));
  for (const page of canvas.pages) {
    assert.equal(Object.values(canvas.boards).filter(b => b.page === page.id).length, perPage[page.id]);
  }
  fs.mkdirSync(path.join(__dirname, 'previews'), {recursive:true});
  const browser = await chromium.launch({executablePath: process.env.CHROMIUM || '/usr/bin/chromium'});
  const errors = [];
  try {
    const page = await browser.newPage({offline:true});
    page.on('pageerror', e => errors.push(e.message));
    page.on('requestfailed', r => errors.push(r.url()));
    for (const file of canvas.order) {
      const {w, h} = canvas.boards[file];
      await page.setViewportSize({width:w, height:h});
      await page.goto(pathToFileURL(path.join(__dirname, 'project', file)).href);
      await page.evaluate(() => document.fonts.ready);
      const result = await page.evaluate(inspect);
      if (result.width !== w || result.height !== h || !result.labels || !result.fonts) {
        errors.push(file + ' ' + JSON.stringify(result));
      }
      if (result.errors.length) errors.push(file + ' ' + result.errors.join(', '));
      if (!check) await page.screenshot({path:preview(file)});
      const png = fs.readFileSync(preview(file));
      assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [w, h], file);
    }
    await checkGallery(page);
  } finally {
    await browser.close();
  }
  if (errors.length) {
    console.error(errors.join('\n'));
    process.exitCode = 1;
  } else {
    console.log(`Checked ${canvas.order.length} offline boards and previews and the gallery at 1280 and 360 px.`);
  }
}

main().catch(e => {console.error(e); process.exitCode = 1;});
