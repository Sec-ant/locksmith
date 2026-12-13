// Bootstrap one pnpmfile module graph per workspace revision.
(async function (files, cwd, platform, version, many, hasGlobal, pathModule) {
  const [major, minor] = (version ?? '').split('.').map(Number)
  const windows = platform === 'win32'
  const path = {
    ...pathModule,
    sep: pathModule.sep,
    delimiter: pathModule.delimiter,
    join(...parts) {
      const nonempty = parts.filter(part => {
        if (typeof part !== 'string') throw TypeError('path.join expects strings')
        return part.length
      })
      let joined = nonempty.join(pathModule.sep)
      // Only an explicit UNC prefix in the first argument denotes a share.
      if (windows && !/^[\\/]{2}[^\\/]/.test(nonempty[0] ?? '')) joined = joined.replace(/^[\\/]{2,}/, '\\')
      return pathModule.normalize(joined)
    },
    resolve: (...parts) => pathModule.resolve(cwd, ...parts),
    relative: (from, to) => pathModule.relative(pathModule.resolve(cwd, from), pathModule.resolve(cwd, to)),
  }
  // LLRT implements path operations for the host platform. Separators for
  // either dialect are platform independent (e.g. converting Rush links).
  const foreign = {sep: windows ? '/' : '\\', delimiter: windows ? ':' : ';'}
  for (const key of Object.keys(path)) {
    if (typeof path[key] === 'function') foreign[key] = () => {
      throw Error('Cross-platform path.' + key + ' requires the native Node loader')
    }
  }
  path.posix = foreign.posix = windows ? foreign : path
  path.win32 = foreign.win32 = windows ? path : foreign
  Object.freeze(foreign)
  Object.freeze(path)
  globalThis.__hookPath = path
  let missingFs
  const sourceLine = frame => frame?.replace(/:\d+\)$/, ')')
  const fs = new Proxy(Object.freeze({
    readFileSync(file, options) {
      const encoding = typeof options === 'object' ? options?.encoding : options
      if (encoding !== 'utf8' && encoding !== 'utf-8') {
        throw Error('pnpmfile readFileSync requires UTF-8 text')
      }
      return __read(file, false)
    },
    existsSync: file => __exists(file),
  }), {
    get(target, key, receiver) {
      const value = Reflect.get(target, key, receiver)
      if (value === undefined && typeof key === 'string') {
        if (missingFs === undefined) {
          missingFs = {key, line: sourceLine(new Error().stack?.split('\n')[1])}
        } else if (missingFs && missingFs.key !== key) {
          missingFs = null
        }
      }
      return value
    }
  })
  globalThis.__hookFS = fs
  const log = (...args) => __log(args.map(String).join(' '))
  globalThis.console = {log, info: log, warn: log, error: log, debug: log}
  // A caught error can still affect a hook's return value. Record missing host
  // capabilities until the caller has accepted or rejected the complete result.
  let unsupportedInput
  function unavailable(message) {
    unsupportedInput ??= Error(message)
    throw unsupportedInput
  }
  function externalEnv(target, key) {
    if (typeof key !== 'string' || Object.hasOwn(target, key)) return
    try { return __env(key) }
    catch (error) { unavailable(error.message) }
  }
  // Replays expose the resolution directory and platform, consistently across revisions.
  const env = new Proxy({INIT_CWD: cwd, PWD: cwd}, {
    get(target, key, receiver) {
      return externalEnv(target, key) ?? Reflect.get(target, key, receiver)
    },
    has(target, key) {
      return externalEnv(target, key) != null || Reflect.has(target, key)
    },
    getOwnPropertyDescriptor(target, key) {
      const value = externalEnv(target, key)
      if (value != null) return {value, enumerable: true, configurable: true, writable: true}
      return Reflect.getOwnPropertyDescriptor(target, key)
    },
    ownKeys() { unavailable('pnpmfile requires the full environment') }
  })
  let nodeRuntime
  const runtime = () => nodeRuntime ??= __nodeRuntime()
  globalThis.process = {platform, cwd: () => cwd, env,
    get arch() { return runtime()[0] },
    versions: {get node() { return runtime()[1] }},
  }
  const functionSource = Function.prototype.call.bind(Function.prototype.toString)
  const cache = new Map()
  const formats = new Map()
  const compileCjs = source => new Function('module', 'exports', 'require', '__filename', '__dirname',
    source.replace(/^#![^\n]*/, '') + '\n')
  // All three entry points classify the physical .js file before executing its body.
  function jsFormat(file) {
    if (formats.has(file)) return formats.get(file)
    const info = {kind: __packageType(file)}
    if (!info.kind) {
      const source = __read(file, true)
      try {
        info.compiled = compileCjs(source)
        info.kind = 'commonjs'
      } catch (error) {
        if (!(error instanceof SyntaxError)) throw error
        info.kind = 'module'
        info.source = source
      }
    }
    formats.set(file, info)
    return info
  }
  function kind(file) {
    if (file.endsWith('.js') || file.endsWith('.ts')) return jsFormat(file).kind
    if (file.endsWith('.mjs') || file.endsWith('.mts')) return 'module'
    if (file.endsWith('.cjs') || file.endsWith('.cts')) return 'commonjs'
    if (file.endsWith('.json')) return 'json'
  }
  globalThis.__hookModuleSource = file => {
    if (kind(file) === 'commonjs') {
      return 'export default globalThis.__hookCjs(import.meta.filename)'
    }
    const info = formats.get(file)
    const source = info?.source ?? __read(file, true)
    if (info) delete info.source
    return source
  }
  function load(file) {
    if (file === 'node:path') return path
    if (file === 'node:path/posix') return path.posix
    if (file === 'node:path/win32') return path.win32
    if (file === 'node:fs') return fs
    if (cache.has(file)) return cache.get(file).exports
    const format = kind(file)
    if (format === 'module') {
      unavailable('Synchronous require() of ES module ' + file + ' needs the native Node loader')
    }
    const module = {exports: {}}
    cache.set(file, module)
    try {
      if (format === 'json') {
        module.exports = JSON.parse(__read(file, true).replace(/^\uFEFF/, ''))
      } else {
        if (format !== 'commonjs' && path.extname(file)) throw Error('Unsupported CommonJS module: ' + file)
        const resolve = id => __resolve(file, id)
        const require = id => load(resolve(id))
        require.resolve = resolve
        const info = formats.get(file)
        const execute = info?.compiled ?? compileCjs(__read(file, true))
        if (info) delete info.compiled
        execute.call(module.exports, module, module.exports, require, file, path.dirname(file))
      }
      return module.exports
    } catch (error) {
      cache.delete(file)
      throw error
    }
  }
  globalThis.__hookCjs = load
  const hooks = []
  let exportsHooks = false
  let localHooks = false
  for (const file of files) {
    const esm = kind(file) === 'module'
    const entry = esm ? await import(file) : load(file)
    const hookMap = entry?.hooks ?? (esm && (!major || major >= 12) ? entry?.default?.hooks : undefined)
    exportsHooks ||= hookMap != null
    if (!hasGlobal || hooks.length > 0) localHooks ||= hookMap != null
    const exported = hookMap ?? {}
    if (entry?.resolvers || entry?.fetchers || exported.resolvers || exported.fetchers) throw Error(file + ' requires custom pnpm resolution')
    for (const phase of ['updateConfig', 'preResolution', 'readPackage', 'afterAllResolved']) {
      if (exported[phase] !== undefined && typeof exported[phase] !== 'function') {
        throw Error(file + ': ' + phase + ' must be a function')
      }
    }
    hooks.push({file, exported, readContext: {log}, afterContext: {log}})
  }
  const groupNames = ['dependencies', 'devDependencies', 'optionalDependencies', 'peerDependencies']
  const phases = name => hooks.filter(h => h.exported[name])
  const object = (value, label) => {
    if (!value || typeof value !== 'object' || Array.isArray(value)) throw Error(label + ' must return an object')
    return value
  }
  async function invoke(h, phase, ...args) {
    const fn = h.exported[phase]
    missingFs = undefined
    try { return await fn(...args) }
    catch (error) {
      let message = error?.message ?? error
      if (message === 'not a function' && missingFs?.key && missingFs.line &&
          error instanceof TypeError && sourceLine(error.stack?.split('\n')[0]) === missingFs.line) {
        message += '; the hook accessed unavailable fs.' + missingFs.key + ' on this line (workspace filesystem is read-only)'
      }
      throw Error(h.file + ' ' + phase + ': ' + message)
    }
  }
  // pnpm passes its complete install options. An unknown option could be a
  // pnpm default, so a hook that branches on it needs the native context.
  function installOptions(values, phase, writable, copyOnce = false) {
    function requireKnown(key) {
      if (typeof key === 'string' && key !== 'then' && !(key in values)) {
        unavailable(phase + ' requires pnpm installation input ' + key)
      }
    }
    return new Proxy(values, {
      get(target, key) { requireKnown(key); return Reflect.get(target, key) },
      has(target, key) { requireKnown(key); return Reflect.has(target, key) },
      ownKeys(target) {
        if (!copyOnce) unavailable(phase + ' requires the full pnpm installation context')
        copyOnce = false
        return Reflect.ownKeys(target)
      },
      getOwnPropertyDescriptor(target, key) { requireKnown(key); return Reflect.getOwnPropertyDescriptor(target, key) },
      set(target, key, value) {
        if (!writable) unavailable(phase + ' mutated pnpm installation inputs')
        return Reflect.set(target, key, value)
      },
      defineProperty(target, key, desc) {
        if (!writable) unavailable(phase + ' mutated pnpm installation inputs')
        return Reflect.defineProperty(target, key, desc)
      },
      deleteProperty(target, key) {
        if (!writable) unavailable(phase + ' mutated pnpm installation inputs')
        return Reflect.deleteProperty(target, key)
      }
    })
  }
  if (major && many && phases('importPackage').length > 1) throw Error('multiple pnpmfiles define importPackage')
  const readers = phases('readPackage')
  async function readPackage(pkg) {
    for (const h of readers) {
      for (const name of groupNames) pkg[name] ??= {}
      pkg = object(await invoke(h, 'readPackage', pkg, major >= 12 ? {log} : h.readContext), 'readPackage')
      for (const name of groupNames) if (pkg[name] != null) object(pkg[name], 'readPackage ' + name)
    }
    return pkg
  }
  return {
    checkInputs() { if (unsupportedInput) throw unsupportedInput },
    exportsHooks,
    checksum: many ? exportsHooks : localHooks,
    configureActive: phases('updateConfig').length > 0,
    read: readers.length > 0,
    after: phases('afterAllResolved').length > 0,
    pre: phases('preResolution').length > 0,
    async configure(config) {
      let chain = phases('updateConfig')
      if (chain.length && !major) throw Error('updateConfig requires the project pnpm version')
      if (major === 9 || major === 10 && minor < 8) return config
      if (!many && hasGlobal) chain = chain.filter(h => h !== hooks[0])
      // Native pnpm supplies its install environment to the first hook.
      // Subsequent hooks see the settings returned by the preceding one.
      const declaredEnv = config.extraEnv
      let edited = false
      const installEnv = new Proxy(major === 12 && minor < 8 ? {} : {npm_command: 'install'}, {
        defineProperty(target, key, desc) {
          edited = true
          return Reflect.defineProperty(target, key, desc)
        },
        deleteProperty(target, key) {
          edited = true
          return Reflect.deleteProperty(target, key)
        }
      })
      if (major >= 12) config.extraEnv = installEnv
      for (const h of chain) {
        const values = {...config, dir: cwd, lockfileDir: cwd}
        const options = installOptions(values, 'updateConfig', true, __copiesConfig(functionSource(h.exported.updateConfig)))
        const updated = object(await invoke(h, 'updateConfig', options), 'updateConfig')
        config = updated === options ? values : updated
        if (config.dir !== cwd || config.lockfileDir !== cwd) throw Error('updateConfig changed the workspace directory')
        delete config.dir
        delete config.lockfileDir
      }
      // An unchanged install environment belongs to the invocation. Only
      // workspace declarations or hook edits participate in convergence.
      if (config.extraEnv === installEnv && !edited) {
        if (declaredEnv === undefined) delete config.extraEnv
        else config.extraEnv = declaredEnv
      }
      return config
    },
    async prepare() {
      let chain = phases('preResolution')
      if (chain.length && !major) throw Error('preResolution requires the project pnpm version')
      if (!many) {
        const global = hasGlobal ? hooks[0] : undefined
        const local = hooks.find(h => h !== global)
        const selected = major === 10 && minor >= 10 && local?.exported.preResolution ? local : global
        chain = chain.filter(h => h === selected)
      }
      const opts = installOptions({lockfileDir: cwd}, 'preResolution', false)
      for (const h of chain) await invoke(h, 'preResolution', opts, {info: log, warn: log})
    },
    publication: readPackage,
    async manifests(members) {
      for (const id of Object.keys(members)) members[id] = await readPackage(members[id])
      return members
    },
    async checkLock(lock) {
      // JSON object equality on the Rust side discards pnpm's override precedence.
      const overrides = JSON.stringify(lock.overrides)
      for (const h of phases('afterAllResolved')) {
        lock = object(await invoke(h, 'afterAllResolved', lock, major >= 12 ? {log} : h.afterContext), 'afterAllResolved')
      }
      if (JSON.stringify(lock.overrides) !== overrides) throw Error('afterAllResolved changes lockfile overrides; the pre-hook resolution is required to reproduce it with pnpm')
      return lock
    }
  }
})
