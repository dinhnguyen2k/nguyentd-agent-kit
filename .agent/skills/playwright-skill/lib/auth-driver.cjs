'use strict';

const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

const DRIVER_VERSION = '1.1.0';
const DEFAULT_ENV_FILE = process.env.E2E_ENV_FILE || path.join(os.homedir(), ['.cogain', 'e2e'].join('-') + '.env');

const APP_DEV_PORTS = Object.freeze({
  interactive: 3001,
  helpdesk: 3002,
  bizdoc: 3003,
  hrm: 3004,
  erp: 3005,
  crm: 3006,
  workflow: 3007,
});

const AUTHENTIK_HOSTS = new Set(['auth.cogain.com.vn']);

function redactSensitiveText(value) {
  return String(value ?? '')
    .replace(/(https?:\/\/[^\s"'<>?#]+)\?[^\s"'<>#]*/gi, '$1?[REDACTED]')
    .replace(/([?&](?:code|state|access_token|id_token|refresh_token|token|client_secret)=)[^&#\s"'<>]*/gi, '$1[REDACTED]')
    .replace(/\bBearer\s+[A-Za-z0-9._~+/=-]+/gi, 'Bearer [REDACTED]')
    .replace(/(["']?(?:password|secret|token|authorization|access_token|refresh_token|id_token|code)["']?\s*[:=]\s*["']?)[^"'\s,;]+/gi, '$1[REDACTED]');
}

function safeUrl(value) {
  try {
    const url = new URL(String(value));
    url.search = '';
    url.hash = '';
    return url.href;
  } catch {
    return redactSensitiveText(value);
  }
}

function safeBody(value, maxLen = 4000) {
  const text = redactSensitiveText(value).slice(0, maxLen);
  try {
    const parsed = JSON.parse(text);
    const redact = (item) => {
      if (Array.isArray(item)) return item.map(redact);
      if (item && typeof item === 'object') {
        return Object.fromEntries(
          Object.entries(item).map(([key, nested]) => [
            key,
            /token|password|secret|authorization|^code$|^state$/i.test(key) ? '[REDACTED]' : redact(nested),
          ]),
        );
      }
      return item;
    };
    return JSON.stringify(redact(parsed));
  } catch {
    return text;
  }
}

function readE2eEnvRaw(envFile = DEFAULT_ENV_FILE) {
  if (!fs.existsSync(envFile)) {
    throw new Error(`Thiếu tệp cấu hình E2E: ${envFile}`);
  }
  const values = {};
  const lines = fs.readFileSync(envFile, 'utf8').split(/\r?\n/);
  for (const line of lines) {
    if (!line.trim() || /^\s*#/.test(line)) continue;
    const match = line.match(/^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*)\s*$/);
    if (match) {
      values[match[1]] = match[2].replace(/^(['"])(.*)\1$/, '$2');
    }
  }
  return values;
}

function readE2eEnv(envFile = DEFAULT_ENV_FILE) {
  const values = readE2eEnvRaw(envFile);
  if (!values.E2E_USERNAME || !values.E2E_PASSWORD) {
    throw new Error(`Thiếu E2E_USERNAME hoặc E2E_PASSWORD trong ${envFile}`);
  }
  return values;
}

/**
 * Tách cặp E2E_USERNAME/E2E_PASSWORD của một tài khoản có tên đăng nhập `label` từ tệp cấu hình.
 * Tìm khóa có giá trị bằng `label`, rồi suy ra khóa mật khẩu cùng tiền tố (USERNAME/USER/LOGIN -> PASSWORD).
 * Không in giá trị bí mật; lỗi chỉ nêu nhãn tài khoản.
 */
function resolveAccountCredentials(label, envFile = DEFAULT_ENV_FILE) {
  const values = readE2eEnvRaw(envFile);
  const userKey = Object.keys(values).find((k) => values[k] === label);
  if (!userKey) throw new Error(`Không tìm thấy tài khoản ${label} trong tệp cấu hình E2E`);
  const passKey = [/USERNAME$/i, /USER$/i, /LOGIN$/i]
    .map((re) => userKey.replace(re, 'PASSWORD'))
    .find((k) => k !== userKey && values[k]) || `${userKey}_PASSWORD`;
  if (!values[passKey]) throw new Error(`Thiếu mật khẩu cho tài khoản ${label} trong tệp cấu hình E2E`);
  return { E2E_USERNAME: label, E2E_PASSWORD: values[passKey] };
}

function probePort(port, host = '127.0.0.1', timeoutMs = 400) {
  return new Promise((resolve) => {
    const socket = net.createConnection({ port, host });
    let settled = false;
    const finish = (listening) => {
      if (settled) return;
      settled = true;
      socket.destroy();
      resolve(listening);
    };
    socket.setTimeout(timeoutMs);
    socket.once('connect', () => finish(true));
    socket.once('timeout', () => finish(false));
    socket.once('error', () => finish(false));
  });
}

async function detectDevServers(apps = Object.keys(APP_DEV_PORTS), host = '127.0.0.1', timeoutMs = 400) {
  const results = await Promise.all(
    apps.map(async (app) => {
      const port = APP_DEV_PORTS[app];
      if (!port) return { app, port: null, url: null, listening: false };
      const listening = await probePort(port, host, timeoutMs);
      return { app, port, url: `http://localhost:${port}`, listening };
    }),
  );
  return results;
}

function resolveBaseUrl({ app, baseUrl, useEnvBaseUrl = false, env } = {}) {
  if (baseUrl) return String(baseUrl).replace(/\/+$/, '');
  if (useEnvBaseUrl) {
    const resolvedEnv = env || readE2eEnv();
    const envBase = process.env.E2E_BASE_URL || resolvedEnv.E2E_BASE_URL;
    if (envBase) return String(envBase).replace(/\/+$/, '');
  }
  if (app && APP_DEV_PORTS[app]) {
    return `http://localhost:${APP_DEV_PORTS[app]}`;
  }
  throw new Error('Không xác định được baseUrl: truyền app (bizdoc|erp|hrm|crm|helpdesk|interactive) hoặc baseUrl.');
}

async function firstVisible(candidates) {
  for (const locator of candidates) {
    if ((await locator.count()) && (await locator.first().isVisible().catch(() => false))) {
      return locator.first();
    }
  }
  return null;
}

async function loginCogain(page, baseUrl, targetRoute = '/', options = {}) {
  const base = String(baseUrl).replace(/\/+$/, '');
  const targetUrl = /^https?:\/\//i.test(targetRoute)
    ? targetRoute
    : `${base}${targetRoute.startsWith('/') ? '' : '/'}${targetRoute}`;
  let env = options.credentials || null;
  const timeoutMs = options.timeoutMs ?? 60000;

  try {
    await page.goto(targetUrl, { waitUntil: 'domcontentloaded', timeout: 30000 });

    let currentUrl = page.url();
    const initial = new URL(currentUrl);
    const baseOrigin = new URL(base).origin;
    const isLocalLogin = (url) => url.origin === baseOrigin && url.pathname.replace(/\/+$/, '') === '/login';
    const waitForRouteSignal = async (timeout) => {
      await page.waitForFunction(({ origin, selector }) => {
        if (window.location.origin !== origin) return true;
        const bodyText = document.body?.innerText || '';
        if (/không thể vào hệ thống|network error|application error|something went wrong|internal server error|unable to connect|failed to fetch/i.test(bodyText)) return true;
        const errorPattern = /error|failed|failure|cannot|unable|unauthorized|forbidden|denied|unavailable|lỗi|không thể|thất bại|không kết nối|đã xảy ra lỗi|timeout/i;
        if ([...document.querySelectorAll('[role="alert"], [aria-live="assertive"]')].some((element) => {
          const style = window.getComputedStyle(element);
          const rect = element.getBoundingClientRect();
          const visible = style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
          return visible && errorPattern.test(element.innerText || element.textContent || '');
        })) return true;
        if (!selector) return false;
        try {
          const element = document.querySelector(selector);
          if (!element) return false;
          const style = window.getComputedStyle(element);
          const rect = element.getBoundingClientRect();
          return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
        } catch {
          return false;
        }
      }, { origin: baseOrigin, selector: isLocalLogin(initial) ? null : options.readySelector || null }, { timeout }).catch(() => {});
    };
    await waitForRouteSignal(
      options.readyTimeoutMs ?? (options.readySelector ? 60000 : isLocalLogin(initial) ? 10000 : 2000),
    );
    const appError = await page.evaluate(() => {
      const bodyText = document.body?.innerText || '';
      const knownError = bodyText.match(/không thể vào hệ thống|network error|application error|something went wrong|internal server error|unable to connect|failed to fetch/i);
      const alertPattern = /error|failed|failure|cannot|unable|unauthorized|forbidden|denied|unavailable|lỗi|không thể|thất bại|không kết nối|đã xảy ra lỗi|timeout/i;
      const alert = [...document.querySelectorAll('[role="alert"], [aria-live="assertive"]')].find((element) => {
        const style = window.getComputedStyle(element);
        const rect = element.getBoundingClientRect();
        const visible = style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
        return visible && alertPattern.test(element.innerText || element.textContent || '');
      });
      return (knownError || (alert && (alert.innerText || alert.textContent || '').trim()) || '').toString().slice(0, 500);
    });
    if (appError) {
      throw new Error(`Ứng dụng hiển thị lỗi trước khi sẵn sàng: ${redactSensitiveText(appError)}`);
    }
    currentUrl = page.url();
    const current = new URL(currentUrl);
    const configuredAuthUrl = options.authentikUrl || process.env.E2E_AUTHENTIK_URL;
    const configuredAuthOrigin = configuredAuthUrl ? new URL(configuredAuthUrl).origin : null;
    const isAuthentikFlow = (AUTHENTIK_HOSTS.has(current.hostname) || current.origin === configuredAuthOrigin) &&
      (/\/if\/|\/application\/o\/authorize|\/auth\/callback|\/flows?\//i.test(current.pathname));

    if (!isAuthentikFlow) {
      if (current.origin !== baseOrigin) {
        throw new Error(`Chuyển hướng ngoài origin không nằm trong danh sách Authentik: ${safeUrl(currentUrl)}`);
      }
      if (isLocalLogin(current)) {
        throw new Error(`Trang /login chưa chuyển hướng tới Authentik: ${safeUrl(currentUrl)}`);
      }
      if (options.readySelector) {
        const ready = await page.locator(options.readySelector).first().isVisible().catch(() => false);
        if (!ready) throw new Error(`Trang chưa sẵn sàng; không thấy --ready-selector '${options.readySelector}'.`);
      }
      return { authenticated: true, skippedLogin: true, url: safeUrl(currentUrl) };
    }
    env = env || options.credentials || readE2eEnv(options.envFile);

    if (!/\/auth\/callback/i.test(current.pathname)) {
      await page.waitForFunction(() => {
        const selectors = [
          'input[name="uidField"]',
          'input[name="username"]',
          'input[name="email"]',
          'input[autocomplete="username"]',
          'input[type="text"]',
        ];
        return selectors.some((selector) => {
          const element = document.querySelector(selector);
          if (!element) return false;
          const style = window.getComputedStyle(element);
          const rect = element.getBoundingClientRect();
          return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0;
        });
      }, { timeout: options.authFormTimeoutMs ?? 15000 }).catch(() => {});
      const username = await firstVisible([
        page.locator('input[name="uidField"]'),
        page.locator('input[name="username"]'),
        page.locator('input[name="email"]'),
        page.locator('input[autocomplete="username"]'),
        page.getByLabel(/email or username/i),
        page.locator('input[type="text"]'),
      ]);
      if (!username) {
        throw new Error(`Không tìm thấy ô tài khoản Authentik tại ${safeUrl(currentUrl)}`);
      }
      await username.fill('');
      await username.pressSequentially(env.E2E_USERNAME, { delay: 25 });

      const password = page.locator('input[type="password"]');
      if ((await password.count()) && (await password.first().isVisible().catch(() => false))) {
        await password.first().pressSequentially(env.E2E_PASSWORD, { delay: 20 });
      }

      const submit = await firstVisible([
        page.locator('button[type="submit"]'),
        page.getByRole('button', { name: /log in|sign in|đăng nhập|continue/i }),
      ]);
      if (!submit) {
        throw new Error(`Không tìm thấy nút đăng nhập Authentik tại ${safeUrl(currentUrl)}`);
      }
      await submit.click();
      await page.waitForTimeout(1500);

      // Hỗ trợ luồng Authentik 2 bước (nhập username trước, password ở bước sau).
      if (
        (AUTHENTIK_HOSTS.has(new URL(page.url()).hostname) || new URL(page.url()).origin === configuredAuthOrigin) &&
        (await password.count()) &&
        (await password.first().isVisible().catch(() => false)) &&
        !(await password.first().inputValue().catch(() => ''))
      ) {
        await password.first().pressSequentially(env.E2E_PASSWORD, { delay: 20 });
        const secondSubmit = await firstVisible([
          page.locator('button[type="submit"]'),
          page.getByRole('button', { name: /log in|sign in|đăng nhập|continue/i }),
        ]);
        if (!secondSubmit) {
          throw new Error('Không tìm thấy nút gửi ở bước mật khẩu Authentik.');
        }
        await secondSubmit.click();
      }
    }

    await page.waitForURL(
      (url) => url.origin === baseOrigin && !url.pathname.includes('/auth/callback'),
      { timeout: timeoutMs },
    );
    const expectedTarget = new URL(targetUrl);
    const normalizePath = (pathname) => pathname.replace(/\/+$/, '') || '/';
    const readyDeadline = Date.now() + (options.readyTimeoutMs ?? 60000);
    const waitForTargetReady = async (timeout) => {
      const isTargetUrl = (url) => url.origin === expectedTarget.origin &&
        normalizePath(url.pathname) === normalizePath(expectedTarget.pathname) &&
        url.search === expectedTarget.search;
      const routeState = await Promise.race([
        page.waitForURL(isTargetUrl, { timeout }).then(() => 'route').catch(() => null),
        page.waitForFunction(() => {
          const bodyText = document.body?.innerText || '';
          if (/không thể vào hệ thống|network error|application error|something went wrong|internal server error|unable to connect|failed to fetch/i.test(bodyText)) return true;
          const alertPattern = /error|failed|failure|cannot|unable|unauthorized|forbidden|denied|unavailable|lỗi|không thể|thất bại|không kết nối|đã xảy ra lỗi|timeout/i;
          return [...document.querySelectorAll('[role="alert"], [aria-live="assertive"]')].some((element) => {
            const style = window.getComputedStyle(element);
            const rect = element.getBoundingClientRect();
            return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0 &&
              alertPattern.test(element.innerText || element.textContent || '');
          });
        }, { timeout }).then(() => 'app-error').catch(() => null),
      ]);
      if (routeState !== 'route' || !options.readySelector) return routeState;
      const handle = await page.waitForFunction(({ selector }) => {
        const bodyText = document.body?.innerText || '';
        const knownError = /không thể vào hệ thống|network error|application error|something went wrong|internal server error|unable to connect|failed to fetch/i.test(bodyText);
        const alertPattern = /error|failed|failure|cannot|unable|unauthorized|forbidden|denied|unavailable|lỗi|không thể|thất bại|không kết nối|đã xảy ra lỗi|timeout/i;
        const visibleAlert = [...document.querySelectorAll('[role="alert"], [aria-live="assertive"]')].some((element) => {
          const style = window.getComputedStyle(element);
          const rect = element.getBoundingClientRect();
          return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0 &&
            alertPattern.test(element.innerText || element.textContent || '');
        });
        if (knownError || visibleAlert) return 'app-error';
        try {
          const element = document.querySelector(selector);
          if (!element) return false;
          const style = window.getComputedStyle(element);
          const rect = element.getBoundingClientRect();
          return style.display !== 'none' && style.visibility !== 'hidden' && rect.width > 0 && rect.height > 0 ? 'ready' : false;
        } catch {
          return false;
        }
      }, { selector: options.readySelector }, { timeout: Math.max(1, readyDeadline - Date.now()) });
      return handle.jsonValue();
    };
    let readiness = null;
    const currentTarget = new URL(page.url());
    const initiallyOnTarget = currentTarget.origin === expectedTarget.origin &&
      normalizePath(currentTarget.pathname) === normalizePath(expectedTarget.pathname) &&
      currentTarget.search === expectedTarget.search;
    try {
      readiness = await waitForTargetReady(
        initiallyOnTarget
          ? Math.max(1, readyDeadline - Date.now())
          : Math.min(15000, Math.max(1, readyDeadline - Date.now())),
      );
    } catch {
      // Timed out or page not ready: readiness stays unresolved and is handled below.
    }
    if (readiness === 'app-error') {
      const message = await page.evaluate(() => (document.body?.innerText || '').slice(0, 500));
      throw new Error(`Ứng dụng hiển thị lỗi sau khi đăng nhập: ${redactSensitiveText(message)}`);
    }
    if (!readiness && !initiallyOnTarget && Date.now() < readyDeadline) {
      await page.goto(targetUrl, {
        waitUntil: 'domcontentloaded',
        timeout: Math.min(15000, Math.max(1, readyDeadline - Date.now())),
      });
      try {
        readiness = await waitForTargetReady(Math.max(1, readyDeadline - Date.now()));
      } catch {
        // Timed out or page not ready: readiness stays unresolved and is handled below.
      }
      if (readiness === 'app-error') {
        const message = await page.evaluate(() => (document.body?.innerText || '').slice(0, 500));
        throw new Error(`Ứng dụng hiển thị lỗi sau khi đăng nhập: ${redactSensitiveText(message)}`);
      }
    }
    if (!readiness) {
      const finalTarget = new URL(page.url());
      if (
        finalTarget.origin !== expectedTarget.origin ||
        normalizePath(finalTarget.pathname) !== normalizePath(expectedTarget.pathname) ||
        finalTarget.search !== expectedTarget.search
      ) {
        throw new Error(`Đăng nhập xong nhưng chưa trở về route đích: ${safeUrl(page.url())}`);
      }
      if (options.readySelector) throw new Error(`Trang chưa sẵn sàng; không thấy --ready-selector '${options.readySelector}'.`);
    }

    return { authenticated: true, skippedLogin: false, url: safeUrl(page.url()) };
  } catch (error) {
    throw new Error(`loginCogain thất bại tại ${safeUrl(page.url())}: ${redactSensitiveText(error.message)}`);
  }
}

// Ngưỡng phải giải trình (không phải SLA): vượt ngưỡng sau warmup trên dữ liệu dev thì phải tách DB/mạng/app trước khi báo đạt.
const API_REVIEW_THRESHOLD_MS = Object.freeze({ read: 1000, write: 2000, file: 5000 });
const GUID_SEGMENT = /[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}/gi;

function apiTimingKind(method, contentType) {
  if (/spreadsheet|octet-stream|pdf|zip|msword|officedocument/i.test(contentType || '')) return 'file';
  return method === 'GET' || method === 'HEAD' ? 'read' : 'write';
}

/** Trả các API chậm nhất và các API vượt ngưỡng giải trình từ `monitors.apiTimings`. */
function summarizeApiTimings(apiTimings, thresholds = API_REVIEW_THRESHOLD_MS, top = 10) {
  const slowest = [...apiTimings].sort((a, b) => b.ms - a.ms).slice(0, top);
  const overThreshold = apiTimings.filter((entry) => entry.ms > (thresholds[entry.kind] ?? thresholds.read));
  return { count: apiTimings.length, thresholds, slowest, overThreshold };
}

function attachMonitors(page, options = {}) {
  const consoleErrors = [];
  const httpErrors = [];
  const requestFailures = [];
  const apiRecords = [];
  const apiTimings = [];
  const apiPattern = options.apiPattern instanceof RegExp ? options.apiPattern : null;
  const record = (list, entry) => {
    if (list.length < 20) list.push(entry);
  };

  const onConsole = (message) => {
    if (message.type() === 'error') {
      record(consoleErrors, { type: 'console', text: redactSensitiveText(message.text()).slice(0, 500) });
    }
  };
  const onPageError = (error) => {
    record(consoleErrors, { type: 'pageerror', text: redactSensitiveText(error.message).slice(0, 500) });
  };
  const onRequestFailed = (request) => {
    record(requestFailures, {
      method: request.method(),
      url: safeUrl(request.url()),
      error: redactSensitiveText(request.failure()?.errorText || 'Request failed').slice(0, 300),
    });
  };
  const onResponse = async (response) => {
    const url = response.url();
    const status = response.status();
    if (status >= 400) {
      record(httpErrors, {
        status,
        method: response.request().method(),
        url: safeUrl(url),
      });
    }
    if (apiPattern && apiPattern.test(url)) {
      const body = await response.text().catch(() => '');
      apiRecords.push({
        method: response.request().method(),
        url: safeUrl(url),
        status,
        body: safeBody(body),
      });
    }
  };

  const onRequestFinished = async (request) => {
    if (!['fetch', 'xhr'].includes(request.resourceType()) || apiTimings.length >= 300) return;
    const timing = request.timing();
    if (!(timing.responseEnd > 0)) return;
    const response = await request.response().catch(() => null);
    const method = request.method();
    let reqPath;
    try {
      reqPath = new URL(request.url()).pathname.replace(GUID_SEGMENT, ':id');
    } catch {
      return;
    }
    apiTimings.push({
      method,
      path: reqPath,
      status: response?.status() ?? null,
      ms: Math.round(timing.responseEnd),
      kind: apiTimingKind(method, response?.headers()['content-type']),
    });
  };

  page.on('console', onConsole);
  page.on('pageerror', onPageError);
  page.on('requestfailed', onRequestFailed);
  page.on('response', onResponse);
  page.on('requestfinished', onRequestFinished);

  return {
    consoleErrors,
    httpErrors,
    requestFailures,
    apiRecords,
    apiTimings,
    detach() {
      page.off('console', onConsole);
      page.off('pageerror', onPageError);
      page.off('requestfailed', onRequestFailed);
      page.off('response', onResponse);
      page.off('requestfinished', onRequestFinished);
    },
  };
}

async function inspectLayoutAndScroll(page, selector) {
  return page.evaluate((targetSelector) => {
    const el = targetSelector ? document.querySelector(targetSelector) : document.body;
    if (!el) return null;
    const rect = el.getBoundingClientRect();
    const style = window.getComputedStyle(el);
    const ancestors = [];
    let current = el;
    while (current && current !== document.documentElement) {
      const cs = window.getComputedStyle(current);
      if (/(auto|scroll|clip|hidden)/i.test(cs.overflowY) || current.scrollHeight > current.clientHeight) {
        ancestors.push({
          tag: current.tagName.toLowerCase(),
          id: current.id || null,
          position: cs.position,
          overflowY: cs.overflowY,
          clientHeight: current.clientHeight,
          scrollHeight: current.scrollHeight,
          clientWidth: current.clientWidth,
          scrollWidth: current.scrollWidth,
        });
      }
      current = current.parentElement;
    }
    return {
      rect: { top: rect.top, left: rect.left, width: rect.width, height: rect.height },
      position: style.position,
      overflowY: style.overflowY,
      scrollWidth: el.scrollWidth,
      clientWidth: el.clientWidth,
      scrollHeight: el.scrollHeight,
      clientHeight: el.clientHeight,
      scrollAncestors: ancestors,
    };
  }, selector);
}

module.exports = {
  DRIVER_VERSION,
  APP_DEV_PORTS,
  readE2eEnv,
  resolveAccountCredentials,
  redactSensitiveText,
  safeUrl,
  safeBody,
  detectDevServers,
  resolveBaseUrl,
  loginCogain,
  attachMonitors,
  summarizeApiTimings,
  API_REVIEW_THRESHOLD_MS,
  inspectLayoutAndScroll,
};
