'use strict';

async function collectUxMetrics(page, options = {}) {
  return page.evaluate((rootSel) => {
    const t0 = performance.now(), vw = innerWidth, vh = innerHeight, root = document.querySelector(rootSel) || document.body;
    const q = (el, sel) => [...el.querySelectorAll(sel)];
    const stCache = new WeakMap(), visCache = new WeakMap();
    const csOf = (el) => { let s = stCache.get(el); if (!s) stCache.set(el, s = getComputedStyle(el)); return s; };
    const isClipOv = (v) => v === 'hidden' || v === 'clip';
    const isVis = (el) => {
      if (!el || !(el instanceof Element)) return false;
      if (visCache.has(el)) return visCache.get(el);
      let ok = false;
      if (!el.closest('[inert], [data-ghost]') && !el.classList.contains('sr-only')) {
        const st = csOf(el), r = el.getBoundingClientRect();
        if (r.width > 1 && r.height > 1 && el.getClientRects().length > 0 && st.clip !== 'rect(0px, 0px, 0px, 0px)' && !/inset\(50%/.test(st.clipPath || '')) {
          ok = true;
          for (let c = el; c && c.nodeType === 1; c = c.parentElement) {
            const cs = csOf(c), cr = c !== el && (isClipOv(cs.overflow) || isClipOv(cs.overflowX) || isClipOv(cs.overflowY)) ? c.getBoundingClientRect() : null;
            if (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse' || +cs.opacity === 0 || (cr && (cr.width <= 1 || cr.height <= 1))) { ok = false; break; }
          }
        }
      }
      return visCache.set(el, ok), ok;
    };
    const isInteractiveHitTarget = (el) => {
      if (!isVis(el) || el.closest('[aria-hidden="true"]')) return false;
      for (let c = el; c && c.nodeType === 1; c = c.parentElement) if (csOf(c).pointerEvents === 'none') return false;
      return true;
    };
    const desc = (el) => !el ? '' : `${el.tagName.toLowerCase()}${el.id ? `#${el.id}` : ''}${typeof el.className === 'string' && el.className.trim() ? `.${el.className.trim().split(/\s+/).slice(0, 2).join('.')}` : ''}`;
    const parseColor = (s) => { const m = String(s || '').match(/^rgba?\(\s*([\d.]+)\s*,\s*([\d.]+)\s*,\s*([\d.]+)(?:\s*,\s*([\d.]+))?\s*\)$/i); return m ? { r: +m[1], g: +m[2], b: +m[3], a: m[4] === undefined ? 1 : +m[4] } : null; };
    const blend = (f, b) => ({ r: f.r * f.a + b.r * (1 - f.a), g: f.g * f.a + b.g * (1 - f.a), b: f.b * f.a + b.b * (1 - f.a), a: 1 });
    const effBg = (el) => { const ls = []; for (let c = el; c && c.nodeType === 1; c = c.parentElement) { const col = parseColor(csOf(c).backgroundColor); if (col && col.a > 0.01) { ls.push(col); if (col.a >= 0.99) break; } } return ls.reduceRight((acc, col) => blend(col, acc), { r: 255, g: 255, b: 255, a: 1 }); };
    const apcaLc = (fg, bg) => {
      const yOf = (c) => { const y = 0.2126729 * ((c.r / 255) ** 2.4) + 0.7151522 * ((c.g / 255) ** 2.4) + 0.072175 * ((c.b / 255) ** 2.4); return y > 0.022 ? y : y + (0.022 - y) ** 1.414; };
      const yt = yOf(fg), yb = yOf(bg);
      if (Math.abs(yb - yt) < 0.0005) return 0;
      return yb > yt ? ((s) => s < 0.1 ? 0 : (s - 0.027) * 100)((yb ** 0.56 - yt ** 0.57) * 1.14) : Math.abs(((s) => s > -0.1 ? 0 : (s + 0.027) * 100)((yb ** 0.65 - yt ** 0.62) * 1.14));
    };
    const stackRoot = (el) => { for (let c = el.parentElement; c && c !== document.documentElement; c = c.parentElement) { const st = csOf(c); if (c.getAttribute('role') === 'dialog' || st.position === 'fixed' || st.position === 'sticky' || (st.position !== 'static' && st.zIndex !== 'auto') || st.transform !== 'none' || +st.opacity < 1) return c; } return document.documentElement; };

    const hardFails = [], signals = [];
    const addHF = (code, message, detail) => hardFails.push({ code, message, detail });
    const addSig = (code, message, detail) => signals.push({ code, message, detail });

    // Overlays & active surface
    const overlays = q(document, '[role="dialog"], [data-slot="dialog-content"], [data-slot="sheet-content"]').filter(isVis);
    let duplicateOverlayCloseCount = 0; const dialogOverloaded = []; const dialogWidthClamped = [];
    const largeMaxWRe = /(?:^|\s)(?:[a-z0-9]+:)*max-w-(?:2xl|3xl|4xl|5xl|6xl|7xl)(?:\s|$)/;
    for (const ov of overlays) {
      const r = ov.getBoundingClientRect();
      const cls = typeof ov.className === 'string' ? ov.className : '';
      if (largeMaxWRe.test(cls) && r.width > 0 && r.width <= 525) {
        dialogWidthClamped.push({ el: desc(ov), className: cls.trim().slice(0, 120), width: Math.round(r.width) });
      }
      const closeBtns = q(ov, 'button').filter((b) => { if (!isVis(b)) return false; const br = b.getBoundingClientRect(), lbl = `${b.getAttribute('aria-label') || ''} ${b.innerText || ''}`.toLowerCase(); return br.top <= r.top + 88 && br.left >= r.right - 120 && (/close|đóng|^[×x✕]$/.test(lbl.trim()) || lbl.includes('close') || lbl.includes('đóng') || b.hasAttribute('data-radix-dialog-close') || (Boolean(b.querySelector('svg')) && !(b.innerText || '').trim())); });
      if (closeBtns.length >= 2) duplicateOverlayCloseCount++;
      const fields = ov.querySelectorAll('input:not([type="hidden"]), select, textarea, [role="combobox"]').length, hasTable = q(ov, 'table').some(isVis), narrowOverflow = r.width <= 520 && (ov.scrollHeight > ov.clientHeight + 4 || ov.scrollWidth > ov.clientWidth + 4);
      if (hasTable || fields > 12 || narrowOverflow) dialogOverloaded.push({ el: desc(ov), hasTable, fields, narrowOverflow, width: Math.round(r.width) });
    }
    if (duplicateOverlayCloseCount > 0) addHF('duplicate_overlay_close', 'Dialog lặp nút đóng X', { duplicateOverlayCloseCount });
    if (dialogOverloaded.length) addHF('dialog_overloaded', 'Dialog quá tải (table / >12 trường / <=520px tràn cuộn)', dialogOverloaded);
    if (dialogWidthClamped.length) addHF('dialog_width_clamped', 'Dialog khai báo max-w-2xl..7xl nhưng bị ép rộng <=525px (kiểm tra sm:max-w-lg nuốt class)', dialogWidthClamped);
    const activeOverlay = overlays[overlays.length - 1] || null, surfaceRoot = activeOverlay || root;
    const surfaceType = activeOverlay ? ((activeOverlay.getAttribute('data-slot') === 'sheet-content' || (activeOverlay.getBoundingClientRect().height >= vh * 0.85 && activeOverlay.getBoundingClientRect().left > vw * 0.25)) ? 'sheet' : 'dialog') : 'page';
    const surfaceFieldCount = q(surfaceRoot, 'input:not([type="hidden"]), select, textarea, [role="combobox"]').filter(isVis).length;

    // Overflow & clipped controls
    const horizontalOverflowPx = Math.max(0, Math.round(document.documentElement.scrollWidth - vw));
    if (horizontalOverflowPx > 2) addHF('horizontal_overflow', `Trang tràn ngang ${horizontalOverflowPx}px`, { horizontalOverflowPx });
    const clippedControls = q(document, 'button, [role="button"], h1, h2, h3, h4, label, [role="tab"], a').slice(0, 120).filter((el) => { if (!isVis(el) || el.closest('td, th') || !(el.innerText || '').trim() || el.clientWidth <= 0 || el.scrollWidth <= el.clientWidth + 2) return false; const st = csOf(el); return st.overflowX === 'hidden' || st.overflow === 'hidden' || st.textOverflow === 'ellipsis'; }).slice(0, 5).map((el) => ({ el: desc(el), text: el.innerText.trim().slice(0, 32), sw: el.scrollWidth, cw: el.clientWidth }));
    if (clippedControls.length) addHF('clipped_controls', 'Nhãn/nút ngoài bảng bị cắt chữ', clippedControls);

    // Interactive targets & overlap
    const interRects = q(document, 'button, a[href], input:not([type="hidden"]), select, textarea, [role="button"], [role="tab"], [role="checkbox"], [role="switch"]').filter(isInteractiveHitTarget).slice(0, 80).map((el) => ({ el, r: el.getBoundingClientRect(), st: csOf(el), sr: stackRoot(el), inter: true }));
    const textRects = q(surfaceRoot, 'h1, h2, h3, p, label, span').filter((el) => isVis(el) && !el.closest('button, a[href], [role="button"], [role="tab"]') && !(el.getAttribute('aria-hidden') === 'true' && !el.textContent.trim()) && [...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim())).slice(0, 40).map((el) => ({ el, r: el.getBoundingClientRect(), sr: stackRoot(el), inter: false, peNone: csOf(el).pointerEvents === 'none' }));
    const pool = [...interRects, ...textRects], smallTargets = [], overlappingControls = []; let nestedInteractiveCount = 0;
    for (let i = 0; i < interRects.length; i++) {
      const { el, r, st } = interRects[i], minDim = Math.min(r.width, r.height);
      if (el.parentElement?.closest('button, a[href], [role="button"]')) nestedInteractiveCount++;
      if (minDim < 24 && !(el.tagName === 'A' && st.display === 'inline' && el.closest('p, li, span, td'))) { const cx = r.left + r.width / 2, cy = r.top + r.height / 2; if (minDim < 20 || interRects.some((o, j) => j !== i && o.r.right > cx - 12 && o.r.left < cx + 12 && o.r.bottom > cy - 12 && o.r.top < cy + 12)) smallTargets.push({ el: desc(el), w: Math.round(r.width), h: Math.round(r.height) }); }
    }
    for (let i = 0; i < pool.length && overlappingControls.length < 5; i++) for (let j = i + 1; j < pool.length && overlappingControls.length < 5; j++) {
      const a = pool[i], b = pool[j];
      if ((!a.inter && !b.inter && !a.peNone && !b.peNone) || a.el.contains(b.el) || b.el.contains(a.el) || a.sr !== b.sr) continue;
      const ix = Math.max(0, Math.min(a.r.right, b.r.right) - Math.max(a.r.left, b.r.left)), iy = Math.max(0, Math.min(a.r.bottom, b.r.bottom) - Math.max(a.r.top, b.r.top));
      if (ix * iy > 4) overlappingControls.push({ a: desc(a.el), b: desc(b.el), areaPx: Math.round(ix * iy) });
    }
    if (smallTargets.length) addHF('small_targets', 'Vùng bấm < 24px không đủ khoảng đệm', smallTargets.slice(0, 5));
    if (nestedInteractiveCount > 0) addHF('nested_interactive', 'Có điều khiển tương tác lồng nhau', { nestedInteractiveCount });
    if (overlappingControls.length) addHF('overlapping_controls', 'Phần tử tương tác/chữ đè lên nhau > 4px²', overlappingControls);

    // Text hygiene & APCA
    const uuidRe = /\b[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}\b/i, i18nRe = /^[a-z][a-zA-Z0-9_]*\.[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_-]+)+$/, jargonRe = /\b(?:WorkItem|undefined|NaN)\b|\[object Object\]/, dupCodeRe = /\b([A-Z0-9_-]{2,20})\s*[-–—:]\s*\1\b/;
    const rawUuidVisible = [], i18nKeyVisible = [], techJargonVisible = [], dupCodePrefixInText = [];
    for (const line of `${surfaceRoot.innerText || ''}\n${root !== surfaceRoot ? root.innerText || '' : ''}`.split(/\r?\n/)) {
      const t = line.trim(); if (!t) continue;
      if (uuidRe.test(t) && rawUuidVisible.length < 5) rawUuidVisible.push(t.slice(0, 80));
      if (i18nRe.test(t) && !t.includes('http') && !t.includes('@') && i18nKeyVisible.length < 5) i18nKeyVisible.push(t.slice(0, 80));
      if (jargonRe.test(t) && techJargonVisible.length < 5) techJargonVisible.push(t.slice(0, 80));
      if (dupCodeRe.test(t) && dupCodePrefixInText.length < 5) dupCodePrefixInText.push(t.slice(0, 80));
    }
    if (rawUuidVisible.length) addHF('raw_uuid_visible', 'Hiển thị UUID thô trên giao diện', rawUuidVisible);
    if (i18nKeyVisible.length) addHF('i18n_key_visible', 'Hiển thị khóa i18n chưa dịch', i18nKeyVisible);
    if (techJargonVisible.length) addHF('tech_jargon_visible', 'Hiển thị thuật ngữ kỹ thuật/runtime', techJargonVisible);
    if (dupCodePrefixInText.length) addSig('dup_code_prefix', 'Văn bản lặp mã (CODE - CODE)', dupCodePrefixInText);

    const apcaHardFails = [], apcaSignals = [], fontPairs = new Set();
    for (const el of [...new Set([...q(surfaceRoot, 'p, span, label, button, a, h1, h2, h3, h4, td, th, li'), ...(root !== surfaceRoot ? q(root, 'p, span, label, button, a, h1, h2, h3, h4, td, th, li') : [])])].filter(isVis).slice(0, 80)) {
      if (![...el.childNodes].some((n) => n.nodeType === 3 && n.textContent.trim()) || el.matches(':disabled, [aria-disabled="true"]')) continue;
      const st = csOf(el), fgRaw = parseColor(st.color); fontPairs.add(`${Math.round(parseFloat(st.fontSize) || 14)}:${st.fontWeight}`); if (!fgRaw) continue;
      const bg = effBg(el), lc = Number(apcaLc(fgRaw.a < 0.99 ? blend(fgRaw, bg) : fgRaw, bg).toFixed(1));
      if (lc < 45 && apcaHardFails.length < 5) apcaHardFails.push({ el: desc(el), lc, text: el.innerText.trim().slice(0, 30) });
      else if (lc >= 45 && lc < 75 && apcaSignals.length < 5) apcaSignals.push({ el: desc(el), lc, text: el.innerText.trim().slice(0, 30) });
    }
    if (apcaHardFails.length) addHF('apca_low_contrast', 'Tương phản chữ APCA Lc < 45', apcaHardFails);
    if (apcaSignals.length) addSig('apca_borderline_contrast', 'Tương phản chữ APCA Lc 45..75 cần lưu ý', apcaSignals);

    // Holistic signals
    const chromeHeightPx = q(document, 'header, nav, aside, [data-slot="sidebar"], [role="banner"], [data-slot="toolbar"], [data-slot="stat-card"]').filter(isVis).reduce((m, c) => { const r = c.getBoundingClientRect(); return (r.top < vh * 0.4 && r.width > vw * 0.4) ? Math.max(m, Math.round(Math.min(r.bottom, vh))) : m; }, 0);
    const dataEls = q(root, 'table, form, [role="grid"], [data-slot="data-table"]').filter(isVis);
    const aboveFoldDataPct = Math.min(100, Math.round(((dataEls.length ? dataEls : [root]).reduce((s, d) => { const r = d.getBoundingClientRect(); return s + Math.max(0, Math.min(r.right, vw) - Math.max(r.left, 0)) * Math.max(0, Math.min(r.bottom, vh) - Math.max(r.top, chromeHeightPx)); }, 0) / Math.max(1, vw * vh)) * 100));
    let maxCardNesting = 0;
    for (const box of q(root, 'div, section, article').filter(isVis).slice(0, 100)) {
      let depth = 0;
      for (let c = box; c && c !== document.body && c.nodeType === 1; c = c.parentElement) { const st = csOf(c), pst = c.parentElement ? csOf(c.parentElement) : null; if ((parseFloat(st.borderTopWidth) >= 1 && st.borderStyle !== 'none') || st.boxShadow !== 'none' || (pst && st.backgroundColor !== 'rgba(0, 0, 0, 0)' && st.backgroundColor !== 'transparent' && st.backgroundColor !== pst.backgroundColor)) depth++; }
      if (depth > maxCardNesting) maxCardNesting = depth;
    }
    if (maxCardNesting >= 4) addSig('excessive_card_nesting', `Lồng ${maxCardNesting} lớp container/card`, { maxCardNesting });

    const alignEls = q(surfaceRoot, 'input:not([type="hidden"]), select, textarea, button, label').filter(isVis).slice(0, 50).map((e) => e.getBoundingClientRect());
    let alignmentDriftCount = 0;
    for (let i = 0; i < alignEls.length; i++) for (let j = i + 1; j < alignEls.length; j++) { const dt = Math.abs(alignEls[i].top - alignEls[j].top), dl = Math.abs(alignEls[i].left - alignEls[j].left); if ((dt >= 2 && dt <= 10 && dl > 20) || (dl >= 2 && dl <= 10 && dt > 15)) { alignmentDriftCount++; break; } }
    if (alignmentDriftCount > 0) addSig('alignment_drift', `Lệch trục 2..10px tại ${alignmentDriftCount} phần tử`, { alignmentDriftCount });

    const leafRects = q(document, 'p, span, h1, h2, h3, h4, label, button, a, input, select, textarea, td, th, img, svg').filter(isVis).slice(0, 220).map((e) => e.getBoundingClientRect()).filter((r) => r.right > 0 && r.left < vw && r.bottom > 0 && r.top < vh && r.width < vw * 0.9);
    const cw = vw / 4, ch = vh / 4; let sumCov = 0, maxLocalCoverage = 0, denseCellsCount = 0;
    for (let gy = 0; gy < 4; gy++) for (let gx = 0; gx < 4; gx++) {
      let hit = 0; for (let sy = 0; sy < 6; sy++) for (let sx = 0; sx < 6; sx++) { const px = gx * cw + ((sx + 0.5) / 6) * cw, py = gy * ch + ((sy + 0.5) / 6) * ch; if (leafRects.some((r) => px >= r.left && px <= r.right && py >= r.top && py <= r.bottom)) hit++; }
      const cov = hit / 36; sumCov += cov; if (cov > maxLocalCoverage) maxLocalCoverage = cov; if (cov > 0.85) denseCellsCount++;
    }
    const whitespaceGrid4x4 = { globalCoverage: +(sumCov / 16).toFixed(2), maxLocalCoverage: +maxLocalCoverage.toFixed(2), denseCellsCount };
    const primaryCtaCount = q(document, 'button, [role="button"], a[role="button"]').filter((el) => { if (!isVis(el) || el.closest('tbody') || el.matches(':disabled, [aria-disabled="true"]')) return false; if (el.matches('[data-variant="primary"], .btn-primary, [data-primary="true"]')) return true; const r = el.getBoundingClientRect(), bg = parseColor(csOf(el).backgroundColor); return r.width >= 56 && r.height >= 28 && bg && bg.a >= 0.7 && ((Math.max(bg.r, bg.g, bg.b) - Math.min(bg.r, bg.g, bg.b)) > 35 || (bg.r < 45 && bg.g < 45 && bg.b < 45)); }).length;
    if (primaryCtaCount >= 3) addSig('competing_primary_ctas', `${primaryCtaCount} nút Primary cạnh tranh nhau`, { primaryCtaCount });

    const isCalendarEl = (el) => Boolean(el.closest('[role="grid"], .rdp, [data-slot="calendar"]'));
    let rowActionCountMax = 0, badgeDensityPerRowMax = 0;
    for (const row of q(document, 'table tbody tr, [data-slot="card"], .card').filter((el) => isVis(el) && !(el.tagName === 'TR' && isCalendarEl(el))).slice(0, 30)) {
      if (row.tagName === 'TR') rowActionCountMax = Math.max(rowActionCountMax, q(row, 'button, a[href], [role="button"]').filter(isVis).length);
      badgeDensityPerRowMax = Math.max(badgeDensityPerRowMax, q(row, '[data-slot="badge"], .badge, [class*="badge"], [class*="pill"], [class*="chip"], [class*="tag"]').filter(isVis).length);
    }
    if (rowActionCountMax >= 4) addSig('high_row_action_density', `Tối đa ${rowActionCountMax} nút trên 1 dòng`, { rowActionCountMax });
    if (badgeDensityPerRowMax >= 4) addSig('high_badge_density', `Tối đa ${badgeDensityPerRowMax} badge trên 1 dòng/card`, { badgeDensityPerRowMax });

    const numRe = /^[+-]?(?:\d{1,3}(?:[.,]\d{3})+|\d+)(?:[.,]\d+)?\s*(?:₫|đ|VND|USD|\$|%)?$/i;
    const numericAlignmentIssues = q(document, 'table tbody td').filter((td) => isVis(td) && !isCalendarEl(td) && numRe.test((td.innerText || '').trim()) && ((csOf(td).textAlign !== 'right' && csOf(td).textAlign !== 'end') || !(csOf(td).fontVariantNumeric || '').includes('tabular-nums'))).slice(0, 5).map((td) => ({ text: td.innerText.trim().slice(0, 24), textAlign: csOf(td).textAlign }));
    if (numericAlignmentIssues.length) addSig('numeric_alignment_issues', 'Cột số/tiền chưa căn phải hoặc thiếu tabular-nums', numericAlignmentIssues);

    const urlDirtyParamsOnInit = [...new URLSearchParams(location.search).entries()].filter(([, v]) => v === '' || v === 'null' || v === 'undefined').map(([k]) => k);
    if (urlDirtyParamsOnInit.length) addSig('url_dirty_params_init', 'URL có query rỗng lúc mới vào', urlDirtyParamsOnInit);

    const somSel = '[role="dialog"], h1, h2, table, form, nav a, button, input:not([type="hidden"]), select, [role="tab"]';
    const inVp = (el) => { const r = el.getBoundingClientRect(); return isVis(el) && r.right >= 0 && r.left <= vw && r.bottom >= 0 && r.top <= vh; };
    const somCap = 35, somSeen = new Set(), somPicked = [];
    const pushSom = (el) => { if (somPicked.length < somCap && !somSeen.has(el) && inVp(el)) { somSeen.add(el); somPicked.push(el); } };
    for (const sc of q(document, 'main, [role="main"], [role="dialog"]')) {
      if (sc.matches(somSel)) pushSom(sc);
      for (const el of q(sc, somSel)) { pushSom(el); if (somPicked.length >= somCap) break; }
      if (somPicked.length >= somCap) break;
    }
    if (somPicked.length < somCap) for (const el of q(document, somSel)) { pushSom(el); if (somPicked.length >= somCap) break; }
    const somElements = somPicked.map((el, idx) => { const r = el.getBoundingClientRect(); return { id: idx + 1, role: el.getAttribute('role') || el.tagName.toLowerCase(), label: (el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.innerText || el.tagName).trim().replace(/\s+/g, ' ').slice(0, 40), bbox: { x: Math.round(r.left), y: Math.round(r.top), width: Math.round(r.width), height: Math.round(r.height) }, selector: desc(el) }; });

    return { viewport: { width: vw, height: vh }, durationMs: +(performance.now() - t0).toFixed(2), hardFails, signals, somElements, metrics: { horizontalOverflowPx, clippedCount: clippedControls.length, overlappingCount: overlappingControls.length, smallTargetsCount: smallTargets.length, nestedInteractiveCount, duplicateOverlayCloseCount, apcaHardFailCount: apcaHardFails.length, rawUuidCount: rawUuidVisible.length, i18nKeyCount: i18nKeyVisible.length, techJargonCount: techJargonVisible.length, dialogOverloadedCount: dialogOverloaded.length, dialogWidthClampedCount: dialogWidthClamped.length, aboveFoldDataPct, chromeHeightPx, maxCardNesting, fontSizeVariants: fontPairs.size, alignmentDriftCount, whitespaceGrid4x4, primaryCtaCount, rowActionCountMax, badgeDensityPerRowMax, numericAlignmentIssuesCount: numericAlignmentIssues.length, surfaceFieldCount, surfaceType, urlDirtyParamsOnInit, dupCodePrefixCount: dupCodePrefixInText.length } };
  }, options.rootSelector || 'main');
}

async function injectSomOverlay(page, elements = []) {
  await page.evaluate((els) => {
    document.getElementById('__cogain_som_overlay__')?.remove();
    const wrap = document.createElement('div'); wrap.id = '__cogain_som_overlay__';
    wrap.style.cssText = 'position:fixed;inset:0;pointer-events:none;z-index:2147483647;';
    for (const { id, bbox: b } of els || []) {
      if (!b || b.width <= 0 || b.height <= 0) continue;
      const box = document.createElement('div');
      box.style.cssText = `position:fixed;left:${b.x}px;top:${b.y}px;width:${b.width}px;height:${b.height}px;border:2px solid #ef4444;box-sizing:border-box;`;
      box.innerHTML = `<span style="position:absolute;left:0;top:${b.y < 16 ? 0 : -15}px;background:#ef4444;color:#fff;font:bold 11px/1.2 monospace;padding:1px 3px;border-radius:2px;">[${id}]</span>`;
      wrap.appendChild(box);
    }
    document.documentElement.appendChild(wrap);
  }, elements);
}

async function removeSomOverlay(page) { await page.evaluate(() => document.getElementById('__cogain_som_overlay__')?.remove()).catch(() => {}); }

async function runBehavioralProbes(page, options = {}) {
  const all = ['keyboard', 'invalid-submit', 'error-500', 'double-submit', 'pending-lock', 'dirty-guard', 'filter-f5'];
  const enabled = new Set(Array.isArray(options.probes) && options.probes.length ? options.probes : all);
  const results = {}, hardFails = [], signals = [], OV = '[role="dialog"], [data-slot="dialog-content"], [data-slot="sheet-content"]';

  const withStub = async (opts, fn) => {
    let count = 0;
    const h = async (route) => {
      const req = route.request();
      if (!['POST', 'PUT', 'PATCH', 'DELETE'].includes(req.method()) || /auth|login|token/i.test(req.url())) return route.continue();
      count++; if (opts.delayMs) await new Promise((r) => setTimeout(r, opts.delayMs));
      return route.fulfill({ status: opts.status || 200, contentType: 'application/json', headers: { 'x-cogain-probe-stub': '1' }, body: JSON.stringify(opts.status >= 400 ? { message: 'Simulated error' } : { ok: true }) });
    };
    await page.route('**/*', h);
    try { return await fn(() => count); } finally { await page.unroute('**/*', h).catch(() => {}); }
  };
  const findScope = () => page.evaluate((sel) => {
    const vis = (e) => e && getComputedStyle(e).display !== 'none' && getComputedStyle(e).visibility !== 'hidden' && e.getBoundingClientRect().width > 0;
    const ov = [...document.querySelectorAll(sel)].filter(vis).pop(), form = (ov || document).querySelector('form') || ov, btn = form?.querySelector('button[type="submit"], button[data-submit]');
    return btn && vis(btn) ? { hasOverlay: Boolean(ov), hasInput: Boolean([...(form?.querySelectorAll('input:not([type="hidden"]):not([disabled]), textarea:not([disabled])') || [])].find(vis)) } : null;
  }, OV);

  if (enabled.has('keyboard')) {
    const obscured = [];
    for (let i = 0; i < 8; i++) {
      await page.keyboard.press('Tab');
      const hit = await page.evaluate(() => {
        const a = document.activeElement; if (!a || a === document.body || a === document.documentElement) return null;
        const r = a.getBoundingClientRect(); if (r.width <= 0 || r.height <= 0 || r.bottom <= 0 || r.top >= innerHeight) return null;
        const top = document.elementFromPoint(Math.min(innerWidth - 1, Math.max(1, r.left + r.width / 2)), Math.min(innerHeight - 1, Math.max(1, r.top + r.height / 2)));
        if (!top || top === a || a.contains(top) || top.contains(a) || top.closest('[role="dialog"]')) return null;
        for (let c = top; c && c !== document.documentElement; c = c.parentElement) if (['fixed', 'sticky'].includes(getComputedStyle(c).position) && (c.matches('header, footer, nav, [role="banner"], [role="contentinfo"]') || (c.getBoundingClientRect().width > innerWidth * 0.5 && c.getBoundingClientRect().height <= 140))) return { tag: a.tagName.toLowerCase(), id: a.id || '', cover: c.tagName.toLowerCase() };
        return null;
      });
      if (hit) obscured.push(hit);
    }
    results.keyboard = obscured.length ? { status: 'FAIL', obscured } : { status: 'PASS' };
    if (obscured.length) hardFails.push({ code: 'probe_keyboard_focus_obscured', message: 'Focus bàn phím bị sticky header/footer che kín (WCAG 2.4.11)', detail: obscured });
  }

  if (enabled.has('invalid-submit')) {
    const scope = await findScope();
    if (!scope) results['invalid-submit'] = { status: 'SKIPPED', reason: 'no_form_submit' };
    else {
      await withStub({ status: 400 }, async () => {
        await page.evaluate(() => { const r = [...document.querySelectorAll('[role="dialog"], form')].pop(); for (const i of r?.querySelectorAll('input:not([type="hidden"]), textarea') || []) i.value = ''; r?.querySelector('button[type="submit"], button[data-submit]')?.click(); });
        await page.waitForTimeout(120);
      });
      const ok = await page.evaluate(() => [...document.querySelectorAll('[aria-invalid="true"]')].some((e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0 && r.bottom > 0 && r.top < innerHeight; }) || [...document.querySelectorAll('[role="alert"], [aria-live="assertive"], [data-sonner-toast], .toast')].some((e) => { const r = e.getBoundingClientRect(); return r.width > 0 && r.height > 0 && (e.innerText || '').trim(); }));
      results['invalid-submit'] = ok ? { status: 'PASS' } : { status: 'FAIL' };
      if (!ok) hardFails.push({ code: 'probe_invalid_submit_silent', message: 'Submit rỗng không gắn [aria-invalid="true"] hay hiện alert/toast lỗi' });
    }
  }

  if (enabled.has('error-500')) {
    const scope = await findScope();
    if (!scope?.hasInput) results['error-500'] = { status: 'SKIPPED', reason: 'no_form_input' };
    else {
      const marker = '__probe_keep_500__';
      await page.evaluate((val) => { const r = [...document.querySelectorAll('[role="dialog"], form')].pop(); const i = [...(r?.querySelectorAll('input:not([type="hidden"]):not([disabled]), textarea:not([disabled])') || [])].find((e) => getComputedStyle(e).display !== 'none'); if (i) { i.value = val; i.dispatchEvent(new Event('input', { bubbles: true })); } }, marker);
      const cnt = await withStub({ status: 500 }, async (g) => { await page.evaluate(() => [...document.querySelectorAll('[role="dialog"], form')].pop()?.querySelector('button[type="submit"], button[data-submit]')?.click()); await page.waitForTimeout(200); return g(); });
      if (!cnt) results['error-500'] = { status: 'SKIPPED', reason: 'no_write_request' };
      else {
        const st = await page.evaluate(({ hasOv, sel }) => { const r = [...document.querySelectorAll('[role="dialog"], form')].pop(); const i = [...(r?.querySelectorAll('input:not([type="hidden"]), textarea') || [])].find((e) => getComputedStyle(e).display !== 'none'); const b = r?.querySelector('button[type="submit"], button[data-submit]'); return { val: i ? i.value : '', ovOpen: !hasOv || [...document.querySelectorAll(sel)].some((e) => e.getBoundingClientRect().width > 0), stuckDisabled: Boolean(b?.disabled || b?.getAttribute('aria-busy') === 'true') }; }, { hasOv: scope.hasOverlay, sel: OV });
        const ok = st.val === marker && st.ovOpen && !st.stuckDisabled;
        results['error-500'] = ok ? { status: 'PASS' } : { status: 'FAIL', ...st };
        if (!ok) hardFails.push({ code: 'probe_error_500_loss', message: 'Lỗi 500 làm mất input, đóng modal hoặc kẹt nút loading', detail: st });
      }
    }
  }

  if (enabled.has('double-submit')) {
    const scope = await findScope();
    if (!scope) results['double-submit'] = { status: 'SKIPPED', reason: 'no_form_submit' };
    else {
      let dis = false;
      const reqCount = await withStub({ status: 200, delayMs: 350 }, async (g) => {
        await page.evaluate(() => { const r = [...document.querySelectorAll('[role="dialog"], form')].pop(); for (const i of r?.querySelectorAll('input:not([type="hidden"]):not([disabled]), textarea:not([disabled])') || []) if (!i.value) { i.value = 'probe_ok'; i.dispatchEvent(new Event('input', { bubbles: true })); } const b = r?.querySelector('button[type="submit"], button[data-submit]'); b?.click(); b?.click(); });
        await page.waitForTimeout(80);
        dis = await page.evaluate(() => { const b = [...document.querySelectorAll('[role="dialog"], form')].pop()?.querySelector('button[type="submit"], button[data-submit]'); return Boolean(b?.disabled || b?.getAttribute('aria-disabled') === 'true' || b?.getAttribute('aria-busy') === 'true'); });
        await page.waitForTimeout(350); return g();
      });
      if (!reqCount) results['double-submit'] = { status: 'SKIPPED', reason: 'no_write_request' };
      else { const ok = reqCount <= 1 && dis; results['double-submit'] = ok ? { status: 'PASS', reqCount, dis } : { status: 'FAIL', reqCount, dis }; if (!ok) hardFails.push({ code: 'probe_double_submit', message: `Bấm đúp gửi ${reqCount} request hoặc nút không khóa loading`, detail: { reqCount, dis } }); }
    }
  }

  if (enabled.has('pending-lock')) {
    const scope = await findScope();
    if (!scope?.hasOverlay) results['pending-lock'] = { status: 'SKIPPED', reason: 'no_overlay_submit' };
    else {
      const res = await withStub({ status: 200, delayMs: 450 }, async (g) => {
        await page.evaluate(() => [...document.querySelectorAll('[role="dialog"]')].pop()?.querySelector('button[type="submit"], button[data-submit]')?.click());
        await page.waitForTimeout(80); if (!g()) return { skipped: true };
        await page.keyboard.press('Escape'); await page.mouse.click(5, 5); await page.waitForTimeout(80);
        const stillOpen = await page.evaluate((sel) => [...document.querySelectorAll(sel)].some((e) => e.getBoundingClientRect().width > 0), OV);
        await page.waitForTimeout(380); return { skipped: false, stillOpen };
      });
      if (res.skipped) results['pending-lock'] = { status: 'SKIPPED', reason: 'no_write_request' };
      else { results['pending-lock'] = res.stillOpen ? { status: 'PASS' } : { status: 'FAIL' }; if (!res.stillOpen) hardFails.push({ code: 'probe_pending_lock_broken', message: 'Overlay đóng mất khi Escape/click ngoài lúc request đang chạy' }); }
    }
  }

  if (enabled.has('dirty-guard')) {
    const hasInp = await page.evaluate((sel) => { const ov = [...document.querySelectorAll(sel)].filter((e) => e.getBoundingClientRect().width > 0).pop(); const i = ov?.querySelector('input:not([type="hidden"]):not([disabled]), textarea:not([disabled])'); if (!i) return false; i.focus(); i.value = '__dirty__'; i.dispatchEvent(new Event('input', { bubbles: true })); return true; }, OV);
    if (!hasInp) results['dirty-guard'] = { status: 'SKIPPED', reason: 'no_overlay_input' };
    else {
      await page.keyboard.press('Escape'); await page.waitForTimeout(120);
      const silent = await page.evaluate((sel) => ![...document.querySelectorAll(sel)].some((e) => e.getBoundingClientRect().width > 0) && ![...document.querySelectorAll('[role="alertdialog"]')].some((e) => e.getBoundingClientRect().width > 0), OV);
      results['dirty-guard'] = silent ? { status: 'SIGNAL', signal: 'silent_dirty_close' } : { status: 'PASS' };
      if (silent) signals.push({ code: 'silent_dirty_close', message: 'Dialog có dữ liệu đang nhập đóng im lặng khi nhấn Escape' });
    }
  }

  if (enabled.has('filter-f5')) {
    const beforePairs = [...new URL(page.url()).searchParams.entries()].filter(([, v]) => v !== '');
    if (!beforePairs.length) results['filter-f5'] = { status: 'SKIPPED', reason: 'no_query_params' };
    else {
      await page.reload({ waitUntil: 'domcontentloaded', timeout: 30000 }); await page.waitForTimeout(150);
      const afterSp = new URL(page.url()).searchParams, lostParams = beforePairs.filter(([k, v]) => afterSp.get(k) !== v).map(([k]) => k);
      const ec = await page.evaluate(() => { const t = document.querySelector('main table, table'); return { hasTable: Boolean(t), rows: t ? t.querySelectorAll('tbody tr').length : 0, hasClearBtn: [...document.querySelectorAll('button, a')].some((b) => /xóa lọc|bỏ lọc|clear|reset/i.test(b.innerText || '')) }; });
      const missingClear = ec.hasTable && ec.rows === 0 && !ec.hasClearBtn, ok = !lostParams.length && !missingClear;
      results['filter-f5'] = ok ? { status: 'PASS' } : { status: 'FAIL', lostParams, missingClear };
      if (lostParams.length) hardFails.push({ code: 'probe_filter_f5_lost', message: 'Query filter bị xóa/mất sau khi F5 reload', detail: lostParams });
      if (missingClear) hardFails.push({ code: 'probe_empty_filtered_no_clear', message: 'Bảng rỗng khi đang có filter nhưng thiếu nút xóa lọc' });
    }
  }

  return { results, hardFails, signals };
}

module.exports = { collectUxMetrics, injectSomOverlay, removeSomOverlay, runBehavioralProbes };
