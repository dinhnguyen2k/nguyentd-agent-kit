// Chỉ lấy số liệu thô trong trang; mọi ngưỡng, công thức tương phản và so sánh nằm ở Rust.
window.__p = (() => {
  const cv = document.createElement('canvas'); cv.width = cv.height = 1;
  const ctx = cv.getContext('2d', { willReadFrequently: true });
  // Canvas hiểu oklch/oklab/color(); trả rgb 8-bit sau khi trộn alpha trên nền trắng, giống lab/primitive-probe.cjs.
  const rgb = (c) => { ctx.fillStyle = '#fff'; ctx.fillRect(0, 0, 1, 1); ctx.fillStyle = c; ctx.fillRect(0, 0, 1, 1); const d = ctx.getImageData(0, 0, 1, 1).data; return [d[0], d[1], d[2]]; };
  const q = (s) => document.querySelector(s);
  const box = (el) => { if (!el) return null; const b = el.getBoundingClientRect(); return { w: +b.width.toFixed(1), h: +b.height.toFixed(1), x: b.x + b.width / 2, y: b.y + b.height / 2 }; };
  const RING = /((?:rgba?|oklch|oklab|color|lab|lch|hsla?)\([^)]*\))\s+(-?[\d.]+)px\s+(-?[\d.]+)px\s+(-?[\d.]+)px\s+(-?[\d.]+)px/g;
  const META = new Set(['offset', 'easing', 'composite', 'computedOffset']);
  const info = (a) => {
    const tg = a.effect && a.effect.target;
    const kf = a.effect && a.effect.getKeyframes ? a.effect.getKeyframes() : [];
    return {
      el: (tg && (tg.getAttribute('data-slot') || tg.getAttribute('role') || tg.tagName)) || '?',
      name: a.animationName || a.transitionProperty || a.constructor.name,
      dur: a.effect && a.effect.getTiming().duration,
      props: [...new Set(kf.flatMap((k) => Object.keys(k)).filter((k) => !META.has(k)))],
    };
  };
  // Ghi mọi animation/transition bắt đầu sau armAnims(); không phụ thuộc thời điểm chụp như getAnimations().
  let started = [];
  const record = (e) => { started.push(...e.target.getAnimations().map(info)); };
  addEventListener('animationstart', record, true);
  addEventListener('transitionrun', record, true);
  const api = {
    viewport: () => [innerWidth, innerHeight],
    lang: () => document.documentElement.lang,
    box: (s) => box(q(s)),
    exists: (s) => !!q(s),
    state: (s) => q(s) && q(s).getAttribute('data-state'),
    isActive: (s) => document.activeElement === q(s),
    active: () => { const el = document.activeElement; return el ? (el.getAttribute('data-t') || el.tagName) : null; },
    sizes: () => {
      const out = {};
      for (const el of document.querySelectorAll('[data-t]')) out[el.getAttribute('data-t')] = box(el);
      out['combobox-trigger'] = box(q('[data-t="combobox-wrap"] button'));
      out['tab-trigger'] = box(q('[data-t="tab1"]'));
      return out;
    },
    focus: () => {
      const el = document.activeElement; if (!el || el === document.body) return null;
      const cs = getComputedStyle(el); const b = el.getBoundingClientRect(); const layers = []; let m;
      RING.lastIndex = 0;
      while ((m = RING.exec(cs.boxShadow))) if (parseFloat(m[5]) > 0) layers.push({ color: m[1], spread: +m[5], rgb: rgb(m[1]) });
      return {
        t: el.getAttribute('data-t') || el.getAttribute('role') || el.tagName, name: (el.getAttribute('aria-label') || el.textContent || '').trim().slice(0, 24),
        w: Math.round(b.width), h: Math.round(b.height), focusVisible: el.matches(':focus-visible'), ringLayers: layers,
        outline: { style: cs.outlineStyle, width: parseFloat(cs.outlineWidth) || 0, rgb: rgb(cs.outlineColor) },
      };
    },
    anims: () => document.getAnimations().map(info),
    armAnims: () => { started = []; },
    contentBox: (s) => { const b = box(q(s)); return b && { w: Math.round(b.w), h: Math.round(b.h) }; },
    closeX: () => { const b = box(q('[data-slot="dialog-content"] > button.absolute')); return b && { w: b.w, h: b.h }; },
    combobox: () => { const b = q('[data-t="combobox-wrap"] button'); return { role: b.getAttribute('role'), ariaExpanded: b.getAttribute('aria-expanded'), ariaHaspopup: b.getAttribute('aria-haspopup'), ariaControls: b.getAttribute('aria-controls') }; },
    colors: (names) => {
      const probe = document.createElement('div'); document.body.appendChild(probe);
      const vars = {};
      for (const n of names) { probe.style.color = `var(${n})`; vars[n] = rgb(getComputedStyle(probe).color); }
      probe.remove();
      return {
        vars,
        placeholder: rgb(getComputedStyle(q('[data-t="input"]'), '::placeholder').color),
        checkboxBorder: rgb(getComputedStyle(q('[data-t="checkbox"]')).borderTopColor),
        switchTrack: rgb(getComputedStyle(q('[data-t="switch"]')).backgroundColor),
      };
    },
    // Chờ trong trang (không qua vòng CDP) để chụp animation đang chạy ngay sau khi lớp nổi xuất hiện.
    waitOpen: (sel, timeout) => new Promise((res) => {
      const t0 = performance.now();
      const tick = () => {
        if (q(sel)) return setTimeout(() => res({ ms: Math.round(performance.now() - t0), anims: [...started, ...api.anims()] }), 40);
        if (performance.now() - t0 > timeout) return res(null);
        requestAnimationFrame(tick);
      };
      tick();
    }),
    // Đo từ pointerenter trên trigger tới khi nội dung mở có trong DOM, bằng đồng hồ của trang.
    armHover: (trig, content) => {
      const s = window.__hv = { t0: null, t1: null };
      q(trig).addEventListener('pointerenter', () => { if (s.t0 == null) s.t0 = performance.now(); }, { once: true });
      const mo = new MutationObserver(() => { if (s.t0 != null && q(content)) { s.t1 = performance.now(); mo.disconnect(); } });
      mo.observe(document.body, { subtree: true, childList: true, attributes: true, attributeFilter: ['data-state'] });
    },
    hoverMs: (timeout) => new Promise((res) => {
      const t = performance.now();
      const tick = () => {
        const s = window.__hv;
        if (s.t1 != null) return res(Math.round(s.t1 - s.t0));
        if (performance.now() - t > timeout) return res(null);
        setTimeout(tick, 5);
      };
      tick();
    }),
  };
  return api;
})();
