(() => {
const el = id => document.getElementById(id)
const page = el('receipt')
const statusLine = el('status')
const usd = n => n == null ? '不限' : '$' + n.toFixed(2)
let clock
let sessionKey = ''
let keyTimer = 0
let importVersion = 0
const configActions = new Map()
const wechat = /MicroMessenger/i.test(navigator.userAgent)
const codexModel = 'gpt-6.2-sol'
const grokModel = 'grok-4.7'

function clearKey() {
  importVersion++
  page.querySelector('.catalog-picker')?.remove()
  sessionKey = ''
  clearTimeout(keyTimer)
  keyTimer = 0
}
function setKey(k) {
  clearKey()
  sessionKey = k
  keyTimer = setTimeout(clearKey, 15 * 60 * 1000)
}
window.addEventListener('pagehide', clearKey)
window.addEventListener('beforeunload', clearKey)

function withKey(id) {
  importVersion++
  page.querySelector('.catalog-picker')?.remove()
  page.querySelector('.rekey')?.remove()
  if (sessionKey) return configActions.get(id)?.action(sessionKey)
  const form = text('form', '', page, 'rekey')
  const fieldLabel = text('label', '为安全起见，请重新输入一次访问密钥以生成配置（仅在当前页面内存使用，不写入存储）', form)
  const input = document.createElement('input')
  input.className = 'input'
  input.type = 'password'
  input.autocomplete = 'off'
  input.required = true
  fieldLabel.append(input)
  const actions = text('div', '', form, 'rekey-actions')
  text('button', '确认并继续', actions, 'btn primary')
  const cancel = text('button', '取消', actions, 'btn small')
  cancel.type = 'button'
  cancel.onclick = () => form.remove()
  form.onsubmit = e => login(e, id)
  form.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
  input.focus()
}

function normalizeRoot(rawUrl) {
  const root = rawUrl.trim().replace(/\/+$/, '').replace(/\/v1$/, '')
  return root.startsWith('https://') ? root : null
}
function toBase64(text) {
  let binary = ''
  for (const byte of new TextEncoder().encode(text)) binary += String.fromCharCode(byte)
  return btoa(binary)
}
function codexLinkToml(name, root, apiKey, model, effort, query = '') {
  const baseUrl = root + '/v1'
  return `model_provider = ${JSON.stringify('custom')}
model = ${JSON.stringify(model)}
review_model = ${JSON.stringify(model)}
model_reasoning_effort = ${JSON.stringify(effort)}

[model_providers.custom]
name = ${JSON.stringify(name)}
base_url = ${JSON.stringify(baseUrl)}
model_catalog_url = ${JSON.stringify(baseUrl + '/models' + query)}
wire_api = ${JSON.stringify('responses')}
supports_websockets = true
requires_openai_auth = false
experimental_bearer_token = ${JSON.stringify(apiKey)}

[model_providers.custom.capabilities]
remote_compaction = ${JSON.stringify('v2')}

[model_providers.custom.http_headers]
X-OpenAI-Actor-Authorization = ${JSON.stringify('proxy-managed')}`
}
function codexFullToml(name, root, apiKey, model, effort, query) {
  return `service_tier = ${JSON.stringify('default')}
experimental_realtime_ws_base_url = ${JSON.stringify(root + '/v1')}
${codexLinkToml(name, root, apiKey, model, effort, query)}

[features]
api_key_model_discovery = true
async_compaction = true
image_generation = true
goals = true`
}
function grokToml(root, apiKey) {
  return `[models]
default = ${JSON.stringify('cpr')}

[model.cpr]
model = ${JSON.stringify(grokModel)}
base_url = ${JSON.stringify(root + '/v1')}
api_key = ${JSON.stringify(apiKey)}
api_backend = ${JSON.stringify('responses')}`
}
function ccSwitchUrl(app, name, root, model, apiKey, toml, models) {
  const config = models ? JSON.stringify({ config:toml, modelCatalog:{ models } }) : toml
  return 'ccswitch://v1/import?' + new URLSearchParams({
    resource:'provider', app, name, homepage:root, endpoint:root + '/v1',
    apiKey, model, enabled:'true', config:toBase64(config),
    ...(models ? { configFormat:'json', apiFormat:'openai_responses' } : { configFormat:'toml' })
  })
}

async function readImport(lineId, root, version, native = false) {
  try {
    const headers = { Authorization:'Bearer ' + sessionKey }
    if (lineId) headers['X-Carpool-Line'] = lineId
    const r = await fetch('/carpool-usage/api/' + (native ? 'grok-route' : 'codex-models'), {
      headers, cache:'no-store', redirect:'error', signal:AbortSignal.timeout(10000)
    })
    if (version !== importVersion) return
    if (r.status === 401 || r.status === 403) {
      clearKey()
      return setLive('warn', '密钥或线路权限已变，请重新验证。')
    }
    if (!r.ok) throw Error()
    const data = await r.json()
    if (version !== importVersion) return
    if (typeof data.public_base_url !== 'string' || normalizeRoot(data.public_base_url) !== root) {
      importVersion++
      page.querySelector('.catalog-picker')?.remove()
      return setLive('warn', '线路地址已变化，请刷新页面并重新选择。')
    }
    if (native) return data
    if (!Array.isArray(data.models)) throw Error()
    if (!data.models.length) return setLive('warn', '没有可导入的模型，请联系管理员检查模型权限。')
    if (!data.capabilities) throw Error()
    return data
  } catch {
    if (version === importVersion) setLive('bad', '读取线路或模型列表失败，请重试。')
  }
}

function modelDetails(parent, info) {
  const e = info.effective ?? {}
  const n = v => v == null ? '未声明' : v.toLocaleString('en-US')
  const state = v => v == null ? '未声明' : v ? '开' : '关'
  const detail = text('details', '', parent)
  text('summary', '窗口 ' + n(e.contextWindow) + ' · ' + (e.inputModalities?.join(' / ') || '输入未声明'), detail)
  text('p', '最大 ' + n(e.maxContextWindow) + ' · 有效 ' + n(e.effectiveWindow) + ' · 压缩 ' + n(e.compact), detail)
  text('p', '函数 ' + state(e.functions) + ' · 补丁 ' + state(e.patch) + ' · 分组 ' + state(e.namespace) + ' · 工具搜索 ' + state(e.search) + ' · 并行声明 ' + state(e.supportsParallelToolCalls), detail)
  text('p', '推理档 ' + (e.reasoningLevels?.join(' / ') || '未声明') + ' · 默认 ' + (e.defaultReasoningLevel || '未声明'), detail)
  if (info.tested) text('p', info.testedAt + ' · 函数、补丁、分组、搜索、多轮及并行调用已实测。', detail)
  if (info.notices?.length) text('p', info.notices.join(' '), info.autoImport ? detail : parent, 'model-limit')
}

async function importCodex(name, root, lineId, expiry, copy) {
  const version = importVersion
  setLive('info', '正在读取可用模型…')
  const catalog = await readImport(lineId, root, version)
  if (!catalog || version !== importVersion) return
  const { models, capabilities } = catalog
  const index = models.findIndex(m => m.model === codexModel)
  if (index > 0) models.unshift(models.splice(index, 1)[0])
  const box = text('section', '', page, 'catalog-picker rekey')
  text('h2', name + ' · 选择 Codex 模型', box)
  text('p', '默认勾选已有 GPT 和编程验证通过的模型。展开每行查看能力与限制。', box)
  const list = text('div', '', box, 'catalog-list')
  const choices = models.map(m => {
    const info = capabilities[m.model] ?? {}
    const row = text('div', '', list, 'catalog-item')
    const label = text('label', '', row)
    const check = text('input', '', label)
    check.type = 'checkbox'
    check.value = m.model
    check.checked = info.autoImport === true
    text('strong', m.displayName || m.model, label)
    text('span', ({verified:'编程已验证', baseline:'原有 GPT', partial:'部分可用'})[info.status] || '待验证', label)
    modelDetails(row, info)
    return {m, check}
  })
  const fields = text('div', '', box, 'catalog-fields')
  const primary = text('select', '', text('label', '默认模型', fields))
  const effort = text('select', '', text('label', '推理档', fields))
  const fallback = !copy && choices.some(({m}) => capabilities[m.model]?.provider === 'xai')
    ? text('select', '', text('label', 'Grok 目录方式', box, 'catalog-mode')) : null
  if (fallback) {
    text('option', '直连远程目录（保留编程工具）', fallback).value = 'remote'
    text('option', '静态目录（关闭模型发现时使用）', fallback).value = 'static'
    fallback.value = 'remote'
    fallback.onchange = () => {
      for (const {m, check} of choices) {
        if (capabilities[m.model]?.provider === 'xai') check.checked = false
      }
      syncModels()
    }
  }
  const note = text('p', '', box, 'model-limit')
  const actions = text('div', '', box, 'rekey-actions')
  const submit = text('button', copy ? '确认复制配置' : '确认导入 CC Switch', actions, 'btn primary')
  const close = text('button', '取消', actions, 'btn small')
  close.onclick = () => { importVersion++; box.remove(); setLive('ok', '已取消') }
  const chosen = () => choices.filter(c => c.check.checked).map(c => c.m)
  function syncEffort() {
    const model = chosen().find(m => m.model === primary.value)
    const levels = model?.reasoningLevels?.length ? model.reasoningLevels : ['high']
    effort.replaceChildren()
    for (const level of levels) text('option', level, effort).value = level
    effort.value = levels.includes(model?.defaultReasoningLevel) && capabilities[primary.value]?.provider === 'xai'
      ? model.defaultReasoningLevel : levels.includes('high') ? 'high' : model?.defaultReasoningLevel || levels[0]
  }
  function syncModels() {
    const selected = chosen()
    const old = primary.value
    primary.replaceChildren()
    for (const m of selected) text('option', m.model, primary).value = m.model
    primary.value = selected.some(m => m.model === old) ? old : selected[0]?.model || ''
    if (primary.value !== old || !effort.value) syncEffort()
    submit.disabled = primary.disabled = effort.disabled = !selected.length
    note.textContent = fallback?.value === 'static'
      ? '静态目录下 Grok 没有专用补丁和工具搜索，最大窗口按标准窗口写入。请主动勾选需要的模型。'
      : !selected.length ? '请主动勾选至少一个模型。'
      : selected.some(m => capabilities[m.model]?.provider === 'xai')
        ? '已选 ' + selected.length + ' 个。Grok 不支持缓存网页搜索。请用 CC Switch 直连并启用模型发现，代理接管或旧静态目录可能丢失工具。'
        : '已选 ' + selected.length + ' 个模型。配置含密钥，请勿转发。'
  }
  for (const {check} of choices) check.onchange = syncModels
  primary.onchange = syncEffort
  syncModels()
  submit.onclick = () => confirmImport(false)
  async function confirmImport(recheck) {
    if (submit.disabled || !sessionKey || version !== importVersion) return
    submit.disabled = true
    const current = await readImport(lineId, root, version)
    if (version !== importVersion) return
    submit.disabled = false
    if (!current) return
    const selected = chosen()
    const first = selected.find(m => m.model === primary.value)
    if (!first) return syncModels()
    if (selected.some(m => {
      const updated = current.models.find(row => row.model === m.model)
      const before = capabilities[m.model]
      const after = current.capabilities[m.model]
      return !updated || !after || JSON.stringify(updated) !== JSON.stringify(m) ||
        JSON.stringify(after) !== JSON.stringify(before)
    })) {
      box.remove()
      return setLive('warn', '模型或权限已变化，请重新选择。')
    }
    const ordered = [first, ...selected.filter(m => m !== first)]
    const remote = copy || (fallback?.value !== 'static' && selected.some(m => capabilities[m.model]?.provider === 'xai'))
    if (ordered.some(m => !/^[A-Za-z0-9._-]{1,128}$/.test(m.model))) {
      return setLive('warn', '所选模型名称无法写入远程目录筛选。')
    }
    const query = '?carpool_models=' + ordered.map(m => m.model).join(',')
    if (query.length > 4096) return setLive('warn', '模型列表过长，请减少选择。')
    const level = effort.value
    const launch = k => {
      if (version !== importVersion || !k) return
      if (expiry != null && expiry <= Date.now()) return setLive('warn', '线路已过期，请刷新页面。')
      if (copy) return copyConfig(codexFullToml(name, root, k, first.model, level, query))
      const toml = codexLinkToml(name, root, k, first.model, level, query)
      importConfig(ccSwitchUrl('codex', name, root, first.model, k, toml, remote ? null : ordered), ordered.length)
    }
    box.remove()
    if (!recheck && navigator.userActivation?.isActive === false) {
      showReady(() => confirmImport(true), copy ? '复制配置' : '导入 CC Switch', '请点击继续，导出前会再次核对权限。')
    } else return launch(sessionKey)
  }
  setLive('info', '请确认模型和推理档。')
  box.scrollIntoView({ behavior:'smooth', block:'nearest' })
}

function text(tag, value, parent = page, cls) {
  const node = document.createElement(tag)
  node.textContent = value
  if (cls) node.className = cls
  parent.append(node)
  return node
}
function setLive(state, msg) {
  el('live').dataset.state = state
  statusLine.textContent = msg
}
function quota(parent, pool) {
  const { pool_name: title, remaining_percent: percent, remaining_usd: remaining } = pool
  const level = percent === 0 ? 'over' : percent > 0 && percent <= 20 ? 'warn' : ''
  const win = text('div', '', parent, level ? 'win win-' + level : 'win')
  const top = text('div', '', win, 'win-top')
  text('span', title, top, 'win-title')
  if (level) text('span', level === 'over' ? '已用尽' : '余量偏低', top, 'win-state')
  const weekly = pool.weekly_used_percent || []
  weekly.forEach((used, i) => {
    const label = '官方周额度' + (weekly.length > 1 ? ' · 账号 ' + (i + 1) : '')
    const pct = n => Number(n.toFixed(1)) + '%'
    const amount = used == null ? '暂无数据' : '已用 ' + pct(used) + ' · 剩余 ' + pct(100 - used)
    const row = text('div', '', win, 'win-detail')
    text('span', label, row)
    text('span', amount, row, 'num')
  })
  if (pool.ledger_stale) text('p', '对账延迟，预算可能不准确', win, 'win-delay')
  const figs = text('div', '', win, 'win-figs')
  if (remaining != null) text('span', '我的可用预算', figs, 'win-label')
  if (percent != null) text('span', Number(percent.toFixed(1)) + '%', figs, 'win-used num')
  text('span', remaining == null ? '不限' : usd(remaining), figs, 'win-left num')
  if (percent != null) {
    const track = text('div', '', win, level ? 'meter is-' + level : 'meter')
    const fill = text('span', '', track)
    requestAnimationFrame(() => { fill.style.setProperty('--p', percent + '%') })
  }
  if (pool.metering_mode === 'quota_percent' && remaining != null) {
    const detail = (label, value) => {
      const row = text('div', '', win, 'win-detail')
      text('span', label, row)
      text('span', value == null ? '待同步' : usd(value), row, 'num')
    }
    detail('我的周上限', pool.allocated_usd)
    detail('本周请求计价', pool.priced_usd)
    detail('额度折算已用', pool.consumed_usd)
    if (pool.pending_usd > 0) detail('其中待对账', pool.pending_usd)
  }
  if (remaining != null && pool.held_usd != null) {
    const row = text('div', '', win, 'win-detail win-holds')
    text('span', '我的临时预留', row)
    text('span', usd(pool.held_usd), row, 'num')
  }
  return win
}
function left(ms) {
  const mins = Math.ceil((ms - Date.now()) / 60000)
  const hours = Math.floor(mins / 60)
  if (hours >= 24) return Math.floor(hours / 24) + '天' + hours % 24 + '小时'
  if (hours) return hours + '小时' + mins % 60 + '分钟'
  return mins + '分钟'
}
function importConfig(url, modelCount) {
  if (url.length > 30000) return setLive('warn', '导入链接过长，请使用「复制配置」。')
  if (wechat) setLive('warn', '微信内置浏览器无法拉起 CC Switch，请使用电脑系统浏览器或复制配置。')
  else if (modelCount) setLive('info', '已准备 ' + modelCount + ' 个模型，请在 CC Switch 确认并切换，再完全退出并重开 ChatGPT。未弹窗可用「复制 Codex 配置」。')
  else setLive('info', '正在拉起 CC Switch…若 2 秒内未弹窗，说明本机未注册 ccswitch:// 协议（Windows 请用官方 .msi 安装版，免安装/Scoop 版请改点「复制配置」）。')
  window.location.href = url
}
async function copyConfig(toml) {
  try {
    await navigator.clipboard.writeText(toml)
    setLive('ok', '已复制')
  } catch (err) { setLive('bad', err.message) }
}
function address(list, name, url, expiry, hasOpenAi, hasXai, ticks, primary = false, lineId = '') {
  const item = text('div', '', list, primary ? 'el-item is-primary' : 'el-item')
  const top = text('div', '', item, 'el-top')
  text('span', name, top, 'el-name')
  const state = text('span', '', top, 'el-state')
  text('div', expiry == null ? '长期有效' : new Date(expiry).toLocaleString() + ' 到期', item, 'el-meta num')
  if (!url) {
    text('div', '暂未配置地址', item, 'el-meta')
    return
  }
  const line = text('div', '', item, 'el-url-row')
  text('span', url, line, 'el-url')
  const copy = text('button', '复制', line, 'btn small')
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(url)
      copy.textContent = '已复制'
    } catch { copy.textContent = '复制失败' }
    setTimeout(() => { copy.textContent = '复制' }, 1600)
  }
  const root = normalizeRoot(url)
  if (!root) return
  let actions
  ticks.push(() => {
    const expired = expiry != null && expiry <= Date.now()
    state.textContent = expired ? '已过期' : '有效'
    state.className = expired ? 'el-state st-expired' : 'el-state st-active'
    actions?.classList.toggle('hidden', expired)
  })
  if ((expiry != null && expiry <= Date.now()) || (!hasOpenAi && !hasXai)) return
  actions = text('div', '', item, 'el-actions')
  function configButton(label, action, primary = false) {
    const id = JSON.stringify([lineId, root, name, label])
    configActions.set(id, { label, action:k => {
      if (expiry != null && expiry <= Date.now()) return setLive('warn', '线路已过期，请刷新页面。')
      return action(k)
    } })
    text('button', label, actions, primary ? 'btn small primary' : 'btn small').onclick = () => withKey(id)
  }
  if (hasOpenAi || hasXai) {
    const title = 'CPR · ' + name
    const label = hasXai ? '导入 CC Switch (Codex)' : '导入 CC Switch'
    configButton(label, () => importCodex(title, root, lineId, expiry, false), true)
    configButton('复制 Codex 配置', () => importCodex(title, root, lineId, expiry, true))
  }
  if (hasXai) {
    const title = 'CPR Grok · ' + name
    const label = '导入 CC Switch (Grok)'
    async function native(copy) {
      const version = importVersion
      if (!await readImport(lineId, root, version, true) || version !== importVersion || !sessionKey) return
      if (expiry != null && expiry <= Date.now()) return setLive('warn', '线路已过期，请刷新页面。')
      const toml = grokToml(root, sessionKey)
      if (copy) return copyConfig(toml)
      importConfig(ccSwitchUrl('grokbuild', title, root, grokModel, sessionKey, toml))
    }
    configButton(label, () => native(false), true)
    configButton('复制 Grok 配置', () => native(true))
  }
}

function render(data) {
  // A refresh may use a different tab's cookie, including for identically named members.
  clearKey()
  configActions.clear()
  clearInterval(clock)
  page.replaceChildren()
  el('member').textContent = data.display_name
  const ticks = []
  const hasOpenAi = (data.providers?.openai?.length ?? 0) > 0
  const hasXai = (data.providers?.xai?.length ?? 0) > 0
  const summary = text('div', '', page, 'access-summary')
  const provs = text('div', '', summary, 'verdict-provs')
  for (const [name, allowed] of [['OpenAI', hasOpenAi], ['Grok', hasXai]]) {
    text('span', allowed ? name : name + ' · 未开通', provs, allowed ? 'verdict-prov is-ok' : 'verdict-prov is-off')
  }
  for (const [provider,pools] of Object.entries(data.providers)) {
    if (!pools.length) continue
    const section = text('section', '', page, 'pool')
    const name = provider === 'openai' ? 'OpenAI' : provider === 'xai' ? 'Grok' : provider
    text('h2', name + ' · 拼车额度', section, 'pool-head')
    for (const pool of pools) {
      const win = quota(section, pool)
      if (pool.reset_at_ms) {
        const reset = text('div', '', win, 'win-foot num')
        ticks.push(() => {
          reset.textContent = pool.reset_at_ms > Date.now() ? left(pool.reset_at_ms) + '后重置' : '已到重置时间'
        })
      }
    }
  }

  const fast = data.fast_policy
  const speed = text('section', '', page, 'speed')
  const row = text('div', '', speed, 'speed-row')
  text('h2', 'Fast 加速', row)
  const badge = text('span', '', row, 'speed-badge')
  if (fast.effective === 'disabled' || !fast.allowed || fast.mode === 'disabled') {
    badge.textContent = '未开通'
    badge.classList.add('is-off')
  } else if (fast.mode === 'enabled') {
    badge.textContent = '管理员已持续开启'
    badge.classList.add('is-active')
  } else {
    badge.textContent = '标准 · 跟随客户端'
  }

  if (fast.allowed && fast.mode !== 'disabled' && fast.mode !== 'enabled' && (fast.mode !== 'timed' || fast.until_ms != null)) {
    const presets = text('div', '', speed, 'speed-presets')
    for (const [title, minutes] of [['30分钟',30],['1小时',60],['2小时',120],['恢复标准',0]]) {
      const query = minutes ? 'mode=timed&minutes=' + minutes : 'mode=default'
      text('button', title, presets).onclick = () => run('fast?' + query, {method:'POST'})
    }
    if (fast.mode === 'timed' && fast.until_ms > Date.now() && fast.effective !== 'disabled') {
      const live = text('div', '', speed, 'speed-live')
      const top = text('div', '', live, 'speed-live-top')
      text('span', '剩余时间', top)
      const countdown = text('span', '', top, 'num')
      const actions = text('div', '', live, 'speed-live-actions')
      text('button', '恢复标准', actions, 'btn small').onclick = () => run('fast?mode=default', {method:'POST'})
      ticks.push(() => {
        const active = fast.until_ms > Date.now()
        presets.classList.toggle('hidden', active)
        live.classList.toggle('hidden', !active)
        badge.classList.toggle('is-active', active)
        badge.textContent = active ? '定时加速中' : '标准 · 跟随客户端'
        if (active) countdown.textContent = left(fast.until_ms)
      })
    }
    text('p', '定时加速到期后自动恢复标准。', speed, 'speed-note')
  }

  const edges = text('section', '', page, 'edge-lines')
  const head = text('div', '', edges, 'el-head')
  text('h2', '接口地址', head)
  const lines = Object.entries(data.lines)
  text('span', lines.length + ' 条加速线', head, 'el-count num')
  text('p', wechat
    ? '当前在微信内置浏览器中，无法拉起 CC Switch，请点右上角改用电脑系统浏览器打开，或使用下方「复制配置」'
    : 'Codex 模型列表需要 CC Switch v4.0.64 或更新版本。导入后请确认切换，完全退出并重开 ChatGPT。模型有变动时请重新导入。未弹窗可用「复制配置」。', edges, 'el-foot')
  const list = text('div', '', edges, 'el-list')
  if (data.free_base_url) address(list, '免费主站', data.free_base_url, null, hasOpenAi, hasXai, ticks, true)
  for (const [id, line] of lines) address(list, line.name, line.public_base_url, line.expires_at_ms, hasOpenAi, hasXai, ticks, false, id)
  if (!data.free_base_url && !lines.length) text('p', '暂无可用地址', list, 'el-meta')
  if (data.new_api || data.budget_error) {
    const budgets = text('section', '', page, 'api-budgets')
    text('h2', 'New API 独立预算', budgets)
    if (data.budget_error) text('p', data.budget_error, budgets, 'budget-alert')
    else for (const b of data.new_api.rows) {
      const figs = text('div', '', budgets, 'win-figs')
      text('span', b.label, figs, 'win-title')
      text('span', b.balance == null ? '暂不可用' : usd(b.balance / data.new_api.unit), figs, 'win-left num')
    }
  }
  const tick = () => ticks.forEach(update => update())
  tick()
  clock = setInterval(tick, 1000)
}

function showSlip(id) {
  el('boot').classList.add('hidden')
  el('loginSlip').classList.toggle('hidden', id !== 'loginSlip')
  el('desk').classList.toggle('hidden', id !== 'desk')
}
function signedOut() {
  clearKey()
  configActions.clear()
  clearInterval(clock)
  page.replaceChildren()
  el('member').textContent = ''
  el('err').textContent = ''
  showSlip('loginSlip')
  document.dispatchEvent(new CustomEvent('cpr:logout'))
}
document.addEventListener('cpr:unauthorized', signedOut)
async function run(action, options, onLogin, force = false) {
  if (action === 'logout') clearKey()
  const buttons = document.querySelectorAll('#loginSlip button:enabled, #receiptSlip button:enabled')
  buttons.forEach(b => { b.disabled = true })
  el('refresh').classList.add('is-syncing')
  setLive('info', '同步中…')
  try {
    const r = await fetch('/carpool-usage/api/' + action, options)
    if ((action === 'logout' && r.ok) || r.status === 401) {
      signedOut()
      if (action !== 'login') return
    }
    if (!r.ok) throw Error(({401:'认证失败',403:'当前操作未获授权',409:'策略已更新，请刷新页面',
      429:'登录次数过多，请稍后重试',503:'服务暂不可用'})[r.status] || '请求失败')
    if (action === 'login') return await onLogin()
    const data = await r.json()
    render(data)
    el('err').textContent = ''
    showSlip('desk')
    if (action === 'me') document.dispatchEvent(new CustomEvent('cpr:auth', { detail: { force } }))
    const delayed = Object.values(data.providers).some(pools => pools.some(p => p.ledger_stale))
    setLive(delayed ? 'warn' : 'ok', (delayed ? '账本对账延迟' : '已刷新') + ' · ' + new Date().toLocaleTimeString())
    return true
  } catch (err) {
    setLive('bad', err.message)
    if (el('desk').classList.contains('hidden')) {
      showSlip('loginSlip')
      el('err').textContent = err.message
    }
  } finally {
    el('refresh').classList.remove('is-syncing')
    buttons.forEach(b => { b.disabled = false })
  }
}
function showReady(action, label, message = '密钥已验证，请点击按钮继续。') {
  page.querySelector('.rekey')?.remove()
  const bar = text('div', '', page, 'rekey')
  text('p', message, bar)
  const actions = text('div', '', bar, 'rekey-actions')
  const go = text('button', '立即' + label, actions, 'btn primary')
  go.type = 'button'
  go.onclick = () => {
    bar.remove()
    if (sessionKey) return action(sessionKey)
    setLive('warn', '密钥已过期，请重新选择线路并验证密钥。')
  }
  const cancel = text('button', '取消', actions, 'btn small')
  cancel.type = 'button'
  cancel.onclick = () => bar.remove()
  page.prepend(bar)
  bar.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
}
function login(e, actionId) {
  e.preventDefault()
  el('err').textContent = ''
  const input = e.target.querySelector('input')
  const key = input.value
  input.value = ''
  if (/\s/.test(key)) {
    if (actionId) setLive('bad', '密钥不能包含空白')
    else el('err').textContent = '密钥不能包含空白'
    return
  }
  return run('login', {method:'POST', headers:{Authorization:'Bearer ' + key}}, async () => {
    clearKey()
    if (!await run('me')) return
    setKey(key)
    if (actionId) {
      const match = configActions.get(actionId)
      if (match) showReady(match.action, match.label)
      else setLive('warn', '可用线路或权限已变更，请重新选择。')
    }
  })
}
el('login').onsubmit = login
el('refresh').onclick = () => run('me', undefined, undefined, true)
el('logout').onclick = () => run('logout', {method:'POST'})
run('me')
})()
