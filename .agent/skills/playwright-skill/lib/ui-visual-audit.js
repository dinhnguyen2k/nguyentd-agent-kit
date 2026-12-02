const fs = require('node:fs');
const path = require('node:path');

/**
 * Audit rendered DOM geometry, scroll traps, visible raw identifiers, and primitive controls.
 * @param {import('playwright').Page} page
 * @param {{ rootSelector?: string, allowRawTable?: boolean }} [options]
 */
async function auditUiSurface(page, options = {}) {
  const rootSelector = options.rootSelector || 'main';
  const allowRawTable = Boolean(options.allowRawTable);

  const raw = await page.evaluate(
    ({ rootSelector: rootSel, allowRawTable: skipRawTable }) => {
      const isVisible = (el) => {
        if (!el || !(el instanceof Element)) return false;
        const style = window.getComputedStyle(el);
        if (style.display === 'none' || style.visibility === 'hidden' || style.opacity === '0') {
          return false;
        }
        const rect = el.getBoundingClientRect();
        return rect.width > 0 && rect.height > 0 && el.getClientRects().length > 0;
      };

      const describeEl = (el) => {
        if (!el) return '';
        const tag = el.tagName ? el.tagName.toLowerCase() : 'node';
        const id = el.id ? `#${el.id}` : '';
        const cls =
          typeof el.className === 'string' && el.className.trim()
            ? `.${el.className.trim().split(/\s+/).slice(0, 3).join('.')}`
            : '';
        return `${tag}${id}${cls}`;
      };

      const findings = [];
      const addSignal = (code, message, samples = [], category = 'taste') => findings.push({
        code, severity: category === 'system_drift' ? 'system_drift' : 'review_signal', category, message, samples: samples.slice(0, 5),
      });
      const rootEl = document.querySelector(rootSel) || document.body;
      const overlayEls = Array.from(
        document.querySelectorAll('[role="dialog"], [data-slot="dialog-content"], [data-slot="sheet-content"]'),
      ).filter(isVisible);

      const scanRoots = [rootEl, ...overlayEls].filter(Boolean);
      const seenText = new Set();
      const uuidSamples = [];
      const tokenSamples = [];
      const uuidRe = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/gi;
      const runtimeTokenRe = /\b(?:undefined|NaN)\b|\[object Object\]/;
      const i18nKeyLineRe = /^[a-z][a-zA-Z0-9_]*\.[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)+$/;

      for (const scanRoot of scanRoots) {
        const text = (scanRoot.innerText || '').trim();
        if (!text) continue;
        for (const line of text.split(/\r?\n/)) {
          const trimmed = line.trim();
          if (!trimmed || seenText.has(trimmed)) continue;
          seenText.add(trimmed);
          const uuidMatches = trimmed.match(uuidRe);
          if (uuidMatches && uuidSamples.length < 5) {
            uuidSamples.push({ sample: uuidMatches[0], line: trimmed.slice(0, 120) });
          }
          if (
            (runtimeTokenRe.test(trimmed) ||
              (i18nKeyLineRe.test(trimmed) && !trimmed.includes('http') && !trimmed.includes('@'))) &&
            tokenSamples.length < 5
          ) {
            tokenSamples.push(trimmed.slice(0, 120));
          }
        }
      }

      if (uuidSamples.length > 0) {
        addSignal('raw_uuid_visible', 'Có thể đang hiển thị định danh thô; cần người đánh giá xác nhận.', [{ count: uuidSamples.length }], 'system_drift');
      }

      if (tokenSamples.length > 0) {
        findings.push({
          code: 'raw_runtime_or_i18n_token',
          severity: 'review_signal',
          category: 'system_drift',
          message: 'Có thể đang hiển thị giá trị runtime hoặc khóa dịch; cần người đánh giá xác nhận.',
          samples: [{ count: tokenSamples.length }],
        });
      }

      const vw = window.innerWidth;
      const vh = window.innerHeight;
      const docScrollW = document.documentElement.scrollWidth;
      if (docScrollW > vw + 2) {
        findings.push({
          code: 'horizontal_page_overflow',
          severity: 'broken',
          message: `Trang bị tràn ngang ngoài viewport (${docScrollW}px > ${vw}px).`,
          samples: [{ scrollWidth: docScrollW, innerWidth: vw }],
        });
      }

      const overlayOverflow = [];
      for (const overlay of overlayEls) {
        const rect = overlay.getBoundingClientRect();
        if (
          rect.right > vw ||
          rect.bottom > vh ||
          rect.left < 0 ||
          rect.top < 0
        ) {
          overlayOverflow.push({
            element: describeEl(overlay),
            width: Math.round(rect.width),
            height: Math.round(rect.height),
            bounds: { left: Math.round(rect.left), top: Math.round(rect.top), right: Math.round(rect.right), bottom: Math.round(rect.bottom) },
            viewport: { width: vw, height: vh },
          });
        }
      }
      if (overlayOverflow.length > 0) {
        findings.push({
          code: 'overlay_viewport_overflow',
          severity: 'broken',
          message: 'Dialog/Sheet vượt quá kích thước khung nhìn.',
          samples: overlayOverflow.slice(0, 5),
        });
      }

      const ignoredScrollSelector =
        '[role="listbox"], [data-radix-popper-content-wrapper], [data-slot="select-content"], [data-slot="command-list"]';
      const nestedScrolls = [];
      for (const scanRoot of scanRoots) {
        const candidates = Array.from(scanRoot.querySelectorAll('*')).filter(isVisible);
        for (const el of candidates) {
          if (el.closest(ignoredScrollSelector)) continue;
          const style = window.getComputedStyle(el);
          if (style.overflowY !== 'auto' && style.overflowY !== 'scroll') continue;
          if (el.scrollHeight <= el.clientHeight + 12 || el.clientHeight <= 0) continue;

          let parent = el.parentElement;
          while (parent && parent !== document.body && parent !== document.documentElement) {
            if (!parent.closest(ignoredScrollSelector) && isVisible(parent)) {
              const pStyle = window.getComputedStyle(parent);
              if (
                (pStyle.overflowY === 'auto' || pStyle.overflowY === 'scroll') &&
                parent.scrollHeight > parent.clientHeight + 12
              ) {
                nestedScrolls.push({
                  child: describeEl(el),
                  ancestor: describeEl(parent),
                });
                break;
              }
            }
            parent = parent.parentElement;
          }
          if (nestedScrolls.length >= 5) break;
        }
      }
      if (nestedScrolls.length > 0) {
        addSignal('nested_vertical_scroll_trap', 'Có vùng cuộn lồng nhau cần đánh giá khả năng gây kẹt thao tác.', nestedScrolls, 'system_drift');
      }

      const denseSplitSamples = [];
      const tables = Array.from(document.querySelectorAll('table')).filter(isVisible);
      for (const table of tables) {
        const headerCols = table.querySelectorAll('thead th').length || table.querySelectorAll('tr:first-child th').length;
        if (headerCols < 9) continue;
        let container = table.parentElement;
        while (container && container !== document.body) {
          const rect = container.getBoundingClientRect();
          if (
            rect.height > 0 &&
            rect.height < 420 &&
            rect.width > 0 &&
            (container.scrollWidth > container.clientWidth * 1.25 ||
              table.scrollWidth > container.clientWidth * 1.25)
          ) {
            denseSplitSamples.push({
              columns: headerCols,
              container: describeEl(container),
              height: Math.round(rect.height),
              clientWidth: Math.round(container.clientWidth),
              scrollWidth: Math.round(Math.max(container.scrollWidth, table.scrollWidth)),
            });
            break;
          }
          container = container.parentElement;
        }
      }
      if (denseSplitSamples.length > 0) {
        findings.push({
          code: 'dense_split_pane_overflow',
          severity: 'system_drift',
          category: 'system_drift',
          message: 'Bảng quá nhiều cột (>= 9) bị nhồi vào khung thấp (< 420px) và tràn ngang lớn.',
          samples: denseSplitSamples.slice(0, 5),
        });
      }

      const rawControls = [];
      const rawSelects = Array.from(document.querySelectorAll('select')).filter(
        (el) => isVisible(el) && el.getAttribute('aria-hidden') !== 'true' && !el.closest('[data-slot]'),
      );
      for (const sel of rawSelects.slice(0, 5)) {
        rawControls.push({ tag: 'select', element: describeEl(sel) });
      }
      if (!skipRawTable) {
        const rawTables = tables.filter(
          (tbl) => !tbl.closest('[data-slot*="table"], .custom-table, [data-print-table]'),
        );
        for (const tbl of rawTables.slice(0, 5)) {
          rawControls.push({ tag: 'table', element: describeEl(tbl) });
        }
      }
      if (rawControls.length > 0) {
        findings.push({
          code: 'raw_html_control',
          severity: 'system_drift',
          category: 'system_drift',
          message: 'Có điều khiển HTML thô; cần đối chiếu với quy ước của màn hình.',
          samples: rawControls.slice(0, 5),
        });
      }

      const smallTargets = Array.from(document.querySelectorAll('button, a, input, select, textarea, [role="button"]'))
        .filter((el) => isVisible(el) && (el.getBoundingClientRect().width < 24 || el.getBoundingClientRect().height < 24))
        .slice(0, 5)
        .map((el) => ({ element: describeEl(el), width: Math.round(el.getBoundingClientRect().width), height: Math.round(el.getBoundingClientRect().height) }));
      if (smallTargets.length) addSignal('small_interaction_target', 'Có mục tiêu tương tác nhỏ hơn 24px; cần đánh giá ngữ cảnh và ngoại lệ.', smallTargets);

      const possibleOcclusions = [];
      const overlaps = [];
      const interactiveEls = Array.from(document.querySelectorAll('button, a[href], input, select, textarea, [role="button"], [role="tab"]'))
        .filter((el) => isVisible(el) && !el.closest('[role="separator"]'))
        .slice(0, 60);
      for (let i = 0; i < interactiveEls.length; i++) {
        const el = interactiveEls[i];
        const rect = el.getBoundingClientRect();
        const top = document.elementFromPoint(rect.left + rect.width / 2, rect.top + rect.height / 2);
        if (top && top !== el && !el.contains(top) && !top.closest('[role="separator"]')) {
          possibleOcclusions.push({ element: describeEl(el), cover: describeEl(top) });
        }
        if (overlaps.length < 5) {
          for (let j = i + 1; j < interactiveEls.length; j++) {
            const other = interactiveEls[j];
            if (el.contains(other) || other.contains(el)) continue;
            const r2 = other.getBoundingClientRect();
            const ix = Math.max(0, Math.min(rect.right, r2.right) - Math.max(rect.left, r2.left));
            const iy = Math.max(0, Math.min(rect.bottom, r2.bottom) - Math.max(rect.top, r2.top));
            if (ix * iy >= 6) {
              overlaps.push({ first: describeEl(el), second: describeEl(other), areaPx: Math.round(ix * iy) });
              if (overlaps.length >= 5) break;
            }
          }
        }
        if (possibleOcclusions.length >= 5 && overlaps.length >= 5) break;
      }
      if (possibleOcclusions.length) addSignal('possible_interaction_occlusion', 'Có thể có lớp phủ lên mục tiêu tương tác; cần kiểm tra trực quan.', possibleOcclusions, 'system_drift');
      if (overlaps.length) addSignal('overlapping_interactive_controls', 'Hai phần tử tương tác chồng diện tích >= 6px²; kiểm tra lại khoảng trống và kích thước cột.', overlaps, 'system_drift');

      const cellBleeds = [];
      for (const cell of Array.from(rootEl.querySelectorAll('table th, table td')).filter(isVisible).slice(0, 120)) {
        const style = window.getComputedStyle(cell);
        const text = (cell.innerText || '').trim();
        if (!text) continue;
        const rect = cell.getBoundingClientRect();
        if (rect.width <= 0) continue;
        const overflowsX = cell.scrollWidth > cell.clientWidth + 4;
        const isEllipsis = style.overflowX === 'hidden' && style.textOverflow === 'ellipsis';
        if (overflowsX && !isEllipsis && style.overflowX === 'visible') {
          cellBleeds.push({ cell: describeEl(cell), scrollWidth: Math.round(cell.scrollWidth), clientWidth: Math.round(cell.clientWidth), text: text.slice(0, 40) });
          if (cellBleeds.length >= 5) break;
        }
      }
      if (cellBleeds.length) addSignal('table_cell_text_bleed', 'Ô bảng tràn nội dung ra ngoài cell mà không cắt ellipsis; kiểm tra độ rộng cột hoặc xuống dòng.', cellBleeds, 'system_drift');

      const singleTabs = [];
      for (const tablist of Array.from(rootEl.querySelectorAll('[role="tablist"]')).filter(isVisible).slice(0, 10)) {
        const visibleTabs = Array.from(tablist.querySelectorAll('[role="tab"]')).filter(isVisible);
        if (visibleTabs.length === 1) {
          singleTabs.push({ tablist: describeEl(tablist), label: (visibleTabs[0].innerText || '').trim().slice(0, 40) });
        }
      }
      if (singleTabs.length) addSignal('single_action_tab_panel', 'Tablist chỉ có đúng 1 tab hiển thị; cân nhắc gộp thẳng vào nội dung thay vì tạo vỏ tab dư thừa.', singleTabs, 'system_drift');

      const lowContrast = [];
      const parseRgb = (colorStr) => {
        const m = String(colorStr || '').match(/^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)$/i);
        if (!m) return null;
        const alpha = m[4] !== undefined ? Number(m[4]) : 1;
        return { r: Number(m[1]), g: Number(m[2]), b: Number(m[3]), alpha };
      };
      const luminanceFromRgb = (rgb) => {
        if (!rgb || rgb.alpha === 0) return null;
        const linear = [rgb.r, rgb.g, rgb.b].map((raw) => {
          const v = raw / 255;
          return v <= 0.04045 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4;
        });
        return 0.2126 * linear[0] + 0.7152 * linear[1] + 0.0722 * linear[2];
      };
      const resolveEffectiveBgLuminance = (startEl) => {
        let cur = startEl;
        while (cur && cur.nodeType === 1) {
          const parsed = parseRgb(window.getComputedStyle(cur).backgroundColor);
          if (parsed && parsed.alpha > 0.05) return luminanceFromRgb(parsed);
          cur = cur.parentElement;
        }
        return null;
      };
      for (const el of Array.from(rootEl.querySelectorAll('p, span, label, button, a, h1, h2, h3')).filter(isVisible).slice(0, 40)) {
        const style = window.getComputedStyle(el);
        const fg = luminanceFromRgb(parseRgb(style.color));
        const bg = resolveEffectiveBgLuminance(el);
        if (fg !== null && bg !== null) {
          const ratio = (Math.max(fg, bg) + 0.05) / (Math.min(fg, bg) + 0.05);
          const fontSizePx = Number.parseFloat(style.fontSize) || 14;
          const weight = Number.parseInt(style.fontWeight, 10) || 400;
          const isLarge = fontSizePx >= 18 || (weight >= 600 && fontSizePx >= 14);
          const threshold = isLarge ? 3.0 : 4.5;
          if (ratio < threshold) {
            lowContrast.push({ element: describeEl(el), contrastRatio: Number(ratio.toFixed(2)), required: threshold });
          }
        }
        if (lowContrast.length >= 5) break;
      }
      if (lowContrast.length) addSignal('possible_low_contrast', 'Có phần tử chữ có độ tương phản WCAG < ngưỡng chuẩn (4.5:1 hoặc 3:1 chữ lớn).', lowContrast, 'system_drift');

      const interactiveNestingSamples = [];
      for (const el of interactiveEls) {
        const parentInteractive = el.parentElement && el.parentElement.closest('button, a[href], [role="button"]');
        if (parentInteractive && parentInteractive !== el) {
          interactiveNestingSamples.push({ child: describeEl(el), parent: describeEl(parentInteractive) });
          if (interactiveNestingSamples.length >= 5) break;
        }
      }
      if (interactiveNestingSamples.length) {
        findings.push({
          code: 'nested_interactive_dom',
          severity: 'broken',
          category: 'broken',
          message: 'Phát hiện điều khiển tương tác lồng nhau (<button>/<a>/[role=button] bên trong nhau) trên DOM thật.',
          samples: interactiveNestingSamples,
        });
      }

      const overlays = Array.from(document.querySelectorAll('[role="dialog"]')).filter(isVisible);
      let duplicateOverlayCloseButtons = 0;
      let dialogScrollHeightRatio = 0;
      const dupOverlaySamples = [];
      for (const ov of overlays) {
        const rect = ov.getBoundingClientRect();
        if (rect.height > 0) {
          dialogScrollHeightRatio = Math.max(dialogScrollHeightRatio, Number((ov.scrollHeight / rect.height).toFixed(2)));
        }
        const closeBtns = Array.from(ov.querySelectorAll('button')).filter((b) => {
          if (!isVisible(b)) return false;
          const br = b.getBoundingClientRect();
          if (br.top > rect.top + 88 || br.left < rect.right - 120) return false;
          const lbl = ((b.getAttribute('aria-label') || '') + ' ' + (b.innerText || '')).toLowerCase();
          return lbl.includes('close') || lbl.includes('đóng') || b.hasAttribute('data-radix-dialog-close') || (b.querySelector('svg') && (b.innerText || '').trim() === '');
        });
        if (closeBtns.length >= 2) {
          duplicateOverlayCloseButtons += 1;
          dupOverlaySamples.push({ dialog: describeEl(ov), closeButtonCount: closeBtns.length });
        }
      }
      if (duplicateOverlayCloseButtons > 0) {
        addSignal('duplicate_overlay_close_dom', 'Dialog/Sheet đang hiển thị nhiều hơn 1 nút đóng (X) ở góc trên phải.', dupOverlaySamples, 'system_drift');
      }

      const scrollContainers = Array.from(rootEl.querySelectorAll('*')).filter((el) => {
        if (!isVisible(el)) return false;
        const st = window.getComputedStyle(el);
        return (st.overflowY === 'auto' || st.overflowY === 'scroll') && el.scrollHeight > el.clientHeight + 24;
      });
      const nestedScrollCount = scrollContainers.filter((el) => el.parentElement && scrollContainers.some((p) => p !== el && p.contains(el))).length;

      let maxBorderedNestingDepth = 0;
      for (const leaf of Array.from(rootEl.querySelectorAll('div, section, article')).filter(isVisible).slice(0, 120)) {
        let depth = 0;
        let cur = leaf;
        while (cur && cur !== rootEl && cur.nodeType === 1) {
          const st = window.getComputedStyle(cur);
          const hasBorder = Number.parseFloat(st.borderTopWidth) >= 1 && st.borderStyle !== 'none';
          const hasRadius = Number.parseFloat(st.borderTopLeftRadius) >= 4;
          if (hasBorder && hasRadius) depth += 1;
          cur = cur.parentElement;
        }
        if (depth > maxBorderedNestingDepth) maxBorderedNestingDepth = depth;
      }
      if (maxBorderedNestingDepth >= 4) {
        addSignal('excessive_card_nesting_dom', `Lồng quá ${maxBorderedNestingDepth} tầng hộp bo viền liên tiếp (card-in-card slop).`, [{ maxBorderedNestingDepth }], 'system_drift');
      }

      let nonGilroyFontCount = 0;
      for (const el of Array.from(rootEl.querySelectorAll('p, span, label, button, th, td, h1, h2, h3')).filter(isVisible).slice(0, 50)) {
        const ff = (window.getComputedStyle(el).fontFamily || '').toLowerCase();
        if (ff && !ff.includes('gilroy') && !ff.includes('app-font-sans')) {
          nonGilroyFontCount += 1;
        }
      }

      const controlHeights = Array.from(rootEl.querySelectorAll('input:not([type="checkbox"]):not([type="radio"]), button')).filter((el) => {
        if (!isVisible(el)) return false;
        const r = el.getBoundingClientRect();
        return r.height >= 24 && r.height <= 48 && r.width >= 60;
      }).slice(0, 30).map((el) => Math.round(el.getBoundingClientRect().height));
      const controlHeightDriftCount = controlHeights.length >= 2
        ? (Math.max(...controlHeights) - Math.min(...controlHeights) > 8 ? 1 : 0)
        : 0;

      const dom_metrics = {
        horizontalOverflowPx: Math.max(0, Math.round(document.documentElement.scrollWidth - vw)),
        nestedScrollCount,
        maxBorderedNestingDepth,
        interactiveNestingCount: interactiveNestingSamples.length,
        duplicateOverlayCloseButtons,
        nonGilroyFontCount,
        dialogScrollHeightRatio,
        controlHeightDriftCount,
      };

      return {
        viewport: { width: vw, height: vh },
        findings,
        dom_metrics,
      };
    },
    { rootSelector, allowRawTable },
  );

  const confirmedErrors = raw.findings.filter((f) => f.severity === 'broken');
  const reviewSignals = raw.findings.filter((f) => f.severity !== 'broken');
  const brokenCount = confirmedErrors.length;
  const systemDriftCount = raw.findings.filter((finding) => finding.severity === 'system_drift').length;
  return {
    pass: brokenCount === 0,
    viewport: raw.viewport,
    findings: raw.findings,
    confirmed_errors: confirmedErrors,
    review_signals: reviewSignals,
    dom_metrics: raw.dom_metrics,
    unmet_preconditions: [],
    summary: {
      brokenCount,
      systemDriftCount,
      totalFindings: raw.findings.length,
    },
  };
}

/**
 * Intercept API requests in-memory so UI states (loading, empty, normal, stress) can be verified without backend changes.
 * @param {import('playwright').Page} page
 * @param {Array<{ pattern: string | RegExp, status?: number, body?: unknown, contentType?: string, delayMs?: number, headers?: Record<string, string> }>} handlers
 */
async function mockApiStates(page, handlers = []) {
  const registered = [];
  for (const item of handlers) {
    const fn = async (route) => {
      if (item.delayMs && item.delayMs > 0) {
        await new Promise((resolve) => setTimeout(resolve, item.delayMs));
      }
      const contentType = item.contentType || 'application/json';
      const bodyStr =
        typeof item.body === 'string' ? item.body : JSON.stringify(item.body === undefined ? {} : item.body);
      await route.fulfill({
        status: item.status || 200,
        contentType,
        headers: item.headers || {},
        body: bodyStr,
      });
    };
    await page.route(item.pattern, fn);
    registered.push({ pattern: item.pattern, fn });
  }
  return async function unrouteAll() {
    for (const entry of registered) {
      await page.unroute(entry.pattern, entry.fn);
    }
  };
}

/**
 * Capture target and optional sibling exemplar screenshots across standard desktop viewports and run DOM visual audits.
 * @param {import('playwright').Page} page
 * @param {{
 *   baseUrl: string,
 *   exemplarPath?: string,
 *   targetPath: string,
 *   outDir: string,
 *   viewports?: Array<{ width: number, height: number }>,
 *   beforeCapture?: (page: import('playwright').Page, ctx: { kind: 'exemplar' | 'target', viewport: { width: number, height: number } }) => Promise<void>,
 *   auditOptions?: { rootSelector?: string, allowRawTable?: boolean },
 *   expectedRoute?: string,
 *   precondition?: (page: import('playwright').Page, ctx: { kind: 'exemplar' | 'target', viewport: { width: number, height: number } }) => Promise<void>,
 *   emptyStateSelector?: string
 * }} params
 */
async function captureSideBySideEvidence(page, params) {
  const {
    baseUrl,
    exemplarPath = null,
    targetPath,
    outDir,
    viewports = [
      { width: 1440, height: 900 },
      { width: 1280, height: 800 },
    ],
    beforeCapture = null,
    expectedRoute = null,
    precondition = null,
    emptyStateSelector = null,
    auditOptions = {},
  } = params;

  if (!Array.isArray(viewports) || viewports.length === 0 || viewports.some((viewport) =>
    !Number.isInteger(viewport?.width) || viewport.width < 320 ||
    !Number.isInteger(viewport?.height) || viewport.height < 240)) {
    throw new TypeError('viewports must contain valid viewport dimensions');
  }
  fs.mkdirSync(outDir, { recursive: true });
  const screenshots = [];
  const audits = [];

  for (const viewport of viewports) {
    await page.setViewportSize(viewport);

    if (exemplarPath) {
      await navigate(page, baseUrl, exemplarPath, expectedRoute || exemplarPath);
      await assertPreconditions(page, precondition, emptyStateSelector, 'exemplar', viewport);
      if (typeof beforeCapture === 'function') {
        await beforeCapture(page, { kind: 'exemplar', viewport });
      }
      const exPath = path.join(outDir, `exemplar-${viewport.width}x${viewport.height}.png`);
      await page.screenshot({ path: exPath, fullPage: false });
      screenshots.push({ kind: 'exemplar', viewport, path: exPath });
    }

    await navigate(page, baseUrl, targetPath, expectedRoute || targetPath);
    await assertPreconditions(page, precondition, emptyStateSelector, 'target', viewport);
    if (typeof beforeCapture === 'function') {
      await beforeCapture(page, { kind: 'target', viewport });
    }
    const tgtPath = path.join(outDir, `target-${viewport.width}x${viewport.height}.png`);
    await page.screenshot({ path: tgtPath, fullPage: false });
    screenshots.push({ kind: 'target', viewport, path: tgtPath });

    const audit = await auditUiSurface(page, auditOptions);
    audits.push({ viewport, ...audit });
  }

  const pass = audits.every((a) => a.pass);
  const report = { pass, baseUrl, exemplarPath, targetPath, screenshots, audits };
  fs.writeFileSync(path.join(outDir, 'ui-audit-report.json'), `${JSON.stringify(report, null, 2)}\n`, 'utf8');
  return { pass, outDir, screenshots, audits };
}

async function navigate(page, baseUrl, route, expectedRoute) {
  const url = new URL(route, baseUrl);
  const response = await page.goto(url.href, { waitUntil: 'domcontentloaded', timeout: 30000 });
  if (!response || response.status() >= 400) throw new Error(`Navigation failed: ${url.pathname}`);
  const actual = new URL(page.url());
  const expected = new URL(expectedRoute, baseUrl);
  if (/authentik|login|sign-in/i.test(`${actual.hostname}${actual.pathname}`)) throw new Error('Navigation redirected to sign-in');
  if (actual.origin !== url.origin || actual.origin !== expected.origin ||
      actual.pathname !== expected.pathname || actual.search !== expected.search) {
    throw new Error(`Unexpected route after navigation: ${actual.origin}${actual.pathname}${actual.search}`);
  }
}

async function assertPreconditions(page, precondition, emptyStateSelector, kind, viewport) {
  if (typeof precondition === 'function') await precondition(page, { kind, viewport });
  if (emptyStateSelector && await page.locator(emptyStateSelector).count() > 0) {
    throw new Error(`Empty-state precondition failed for ${kind} at ${viewport.width}x${viewport.height}`);
  }
}

module.exports = {
  auditUiSurface,
  mockApiStates,
  captureSideBySideEvidence,
};
