import { pathToFileURL } from 'node:url';
import { dirname, join, resolve } from 'node:path';
import { existsSync, realpathSync } from 'node:fs';

const APP_DIR = process.env.COGAIN_FASTCHECK_APP_DIR;
const OUT_DIR = process.env.COGAIN_FASTCHECK_OUTDIR;
const MODE = process.env.COGAIN_FASTCHECK_MODE || 'fast';

if (!APP_DIR) {
  throw new Error('[vite.fastcheck] Missing COGAIN_FASTCHECK_APP_DIR');
}
const resolvedAppDir = realpathSync(resolve(APP_DIR));
const resolveContainedOutDir = (rawOut) => {
  if (!rawOut || rawOut === '/' || rawOut.includes('\0')) {
    throw new Error(`[vite.fastcheck] Refusing unsafe COGAIN_FASTCHECK_OUTDIR: "${rawOut || ''}"`);
  }
  const absOut = resolve(resolvedAppDir, rawOut);
  const parentReal = existsSync(absOut) ? realpathSync(absOut) : join(realpathSync(dirname(absOut)), absOut.split('/').pop());
  const allowedAppTmp = join(resolvedAppDir, 'node_modules', '.tmp', 'fastcheck-dist');
  const inShm = parentReal.startsWith('/dev/shm/cogain-fastcheck-');
  const inAppTmp = parentReal === allowedAppTmp || parentReal.startsWith(`${allowedAppTmp}.`) || parentReal.startsWith(`${allowedAppTmp}/`);
  if (!inShm && !inAppTmp) {
    throw new Error(`[vite.fastcheck] COGAIN_FASTCHECK_OUTDIR outside allowed temp roots: "${parentReal}"`);
  }
  return parentReal;
};
const SAFE_OUT_DIR = resolveContainedOutDir(OUT_DIR);

const { loadConfigFromFile, mergeConfig } = await import(
  pathToFileURL(join(APP_DIR, 'node_modules/vite/dist/node/index.js')).href
);

const VIRTUAL_LUCIDE_ID = '\0virtual:cogain-fastcheck-lucide-dynamic';
const LUCIDE_DEFAULT_PROXY_STUB = `const cache = Object.create(null);
export default new Proxy(cache, {
  has: () => true,
  ownKeys: () => [],
  getOwnPropertyDescriptor: () => ({ enumerable: true, configurable: true }),
  get: (_, prop) => {
    if (typeof prop !== 'string') return undefined;
    if (!(prop in cache)) {
      cache[prop] = () => Promise.resolve({ default: () => null });
    }
    return cache[prop];
  },
});
`;

function cogainFastcheckLucidePlugin() {
  return {
    name: 'cogain-fastcheck-lucide-default-stub',
    enforce: 'pre',
    resolveId(id) {
      return id === 'lucide-react/dynamicIconImports' ? VIRTUAL_LUCIDE_ID : null;
    },
    load(id) {
      return id === VIRTUAL_LUCIDE_ID ? LUCIDE_DEFAULT_PROXY_STUB : null;
    },
  };
}

const SKIP_EXTERNAL_EXT_RE =
  /\.(css|scss|sass|less|styl|pcss|png|jpe?g|gif|svg|webp|avif|ico|woff2?|ttf|eot|otf|wasm)(\?.*)?$/i;
const SKIP_EXTERNAL_QUERY_RE = /[?&](url|raw|inline|worker|sharedworker)\b/i;

function cogainFastcheckExternalNodeModulesPlugin() {
  const sharedDir = resolve(resolvedAppDir, '../shared');
  const sharedDirReal = existsSync(sharedDir) ? realpathSync(sharedDir) : sharedDir;
  const resolveCache = new Map();
  const getPkgContext = (importer) => {
    const norm = importer.split('?')[0].replace(/\\/g, '/');
    if (norm === resolvedAppDir || norm.startsWith(`${resolvedAppDir}/`)) {
      return 'app';
    }
    if (norm === sharedDirReal || norm.startsWith(`${sharedDirReal}/`)) {
      return 'shared';
    }
    const nmIdx = norm.lastIndexOf('/node_modules/');
    if (nmIdx >= 0) {
      const rest = norm.slice(nmIdx + '/node_modules/'.length);
      const parts = rest.split('/');
      const pkgLen = parts[0]?.startsWith('@') && parts.length > 1 ? 2 : 1;
      return `${norm.slice(0, nmIdx)}/node_modules/${parts.slice(0, pkgLen).join('/')}`;
    }
    return dirname(norm);
  };

  return {
    name: 'cogain-fastcheck-external-node-modules',
    enforce: 'pre',
    async resolveId(source, importer, options) {
      if (
        !importer ||
        source.startsWith('\0') ||
        source.startsWith('.') ||
        source.startsWith('/') ||
        source.startsWith('@/') ||
        source.startsWith('@shared') ||
        source === 'lucide-react/dynamicIconImports' ||
        SKIP_EXTERNAL_QUERY_RE.test(source)
      ) {
        return null;
      }

      const hasCustom = Boolean(options?.custom && Object.keys(options.custom).length > 0);
      const hasAttrs = Boolean(options?.attributes && Object.keys(options.attributes).length > 0);
      const cacheKey = !hasCustom && !hasAttrs ? `${getPkgContext(importer)}\0${source}\0${options?.isEntry ? 1 : 0}` : null;
      if (cacheKey && resolveCache.has(cacheKey)) {
        return resolveCache.get(cacheKey);
      }

      const resolved = await this.resolve(source, importer, { ...options, skipSelf: true });
      let result = resolved || null;
      if (resolved) {
        const normId = resolved.id.replace(/\\/g, '/');
        if (normId.includes('/node_modules/') && !SKIP_EXTERNAL_EXT_RE.test(normId)) {
          result = { id: resolved.id, external: true };
        }
      }
      if (cacheKey) {
        resolveCache.set(cacheKey, result);
      }
      return result;
    },
  };
}

function flattenPlugins(plugins) {
  const flat = [];
  for (const entry of plugins || []) {
    if (!entry) continue;
    if (Array.isArray(entry)) {
      flat.push(...flattenPlugins(entry));
    } else {
      flat.push(entry);
    }
  }
  return flat;
}

export default async function defineFastcheckConfig(env) {
  const loaded = await loadConfigFromFile(env, join(APP_DIR, 'vite.config.ts'), APP_DIR);
  const baseConfig = loaded && loaded.config ? loaded.config : {};

  if (MODE === 'prod-parity') {
    return mergeConfig(baseConfig, {
      build: {
        outDir: SAFE_OUT_DIR,
        emptyOutDir: true,
        minify: false,
        cssMinify: false,
        sourcemap: false,
        reportCompressedSize: false,
        modulePreload: false,
      },
    });
  }

  const allPlugins = flattenPlugins(baseConfig.plugins);
  let foundGenerator = false;
  let foundSplitter = false;
  const filteredPlugins = allPlugins.filter((plugin) => {
    const name = typeof plugin?.name === 'string' ? plugin.name : '';
    if (name === 'tanstack:router-generator') {
      foundGenerator = true;
      return false;
    }
    if (name.startsWith('tanstack-router:code-splitter')) {
      foundSplitter = true;
      return false;
    }
    return true;
  });

  if (!foundGenerator || !foundSplitter) {
    throw new Error(
      `[vite.fastcheck] Expected TanStack Router plugins not found (generator=${foundGenerator}, splitter=${foundSplitter}). Refusing silent fallback to avoid mutating tracked routeTree.gen.ts.`,
    );
  }

  baseConfig.plugins = filteredPlugins;

  return mergeConfig(baseConfig, {
    plugins: [cogainFastcheckLucidePlugin(), cogainFastcheckExternalNodeModulesPlugin()],
    build: {
      outDir: SAFE_OUT_DIR,
      emptyOutDir: true,
      minify: false,
      cssMinify: false,
      sourcemap: false,
      reportCompressedSize: false,
      modulePreload: false,
      rollupOptions: {
        treeshake: false,
        onwarn(warning, warn) {
          if (warning.code === 'UNUSED_EXTERNAL_IMPORT') return;
          warn(warning);
        },
      },
    },
  });
}
