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
function codexLinkToml(name, root, apiKey, model = codexModel, effort = 'high') {
  const baseUrl = root + '/v1'
  return `model_provider = ${JSON.stringify('custom')}
model = ${JSON.stringify(model)}
review_model = ${JSON.stringify(model)}
model_reasoning_effort = ${JSON.stringify(effort)}

[model_providers.custom]
name = ${JSON.stringify(name)}
base_url = ${JSON.stringify(baseUrl)}
model_catalog_url = ${JSON.stringify(baseUrl + '/models')}
wire_api = ${JSON.stringify('responses')}
supports_websockets = true
requires_openai_auth = false
experimental_bearer_token = ${JSON.stringify(apiKey)}

[model_providers.custom.capabilities]
remote_compaction = ${JSON.stringify('v2')}

[model_providers.custom.http_headers]
X-OpenAI-Actor-Authorization = ${JSON.stringify('proxy-managed')}`
}
function codexFullToml(name, root, apiKey) {
  return `service_tier = ${JSON.stringify('default')}
experimental_realtime_ws_base_url = ${JSON.stringify(root + '/v1')}
${codexLinkToml(name, root, apiKey)}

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

async function importCodex(name, root, key, expiry) {
  const version = importVersion
  setLive('info', '正在读取可用模型…')
  let models
  try {
    const r = await fetch('/carpool-usage/api/codex-models', {
      headers:{ Authorization:'Bearer ' + key }, cache:'no-store', redirect:'error',
      signal:AbortSignal.timeout(10000)
    })
    if (version !== importVersion) return
    if (r.status === 401 || r.status === 403) {
      clearKey()
      return setLive('warn', '请再次点击导入，重新验证访问密钥。')
    }
    if (!r.ok) throw Error()
    models = (await r.json()).models
    if (!Array.isArray(models)) throw Error()
  } catch {
    if (version === importVersion) setLive('bad', '读取模型列表失败，请重试或使用「复制 Codex 配置」。')
    return
  }
  if (version !== importVersion) return
  if (!models.length) return setLive('warn', '没有可导入的模型，请联系管理员检查模型权限。')
  const index = models.findIndex(m => m.model === codexModel)
  if (index > 0) models.unshift(models.splice(index, 1)[0])
  const first = models[0]
  const levels = first.reasoningLevels
  const effort = !levels?.length || levels.includes('high') ? 'high' : first.defaultReasoningLevel || levels[0]
  const launch = k => {
    if (version !== importVersion) return
    if (expiry != null && expiry <= Date.now()) return setLive('warn', '线路已过期，请刷新页面。')
    const toml = codexLinkToml(name, root, k, first.model, effort)
    importConfig(ccSwitchUrl('codex', name, root, first.model, k, toml, models), models.length)
  }
  if (navigator.userActivation?.isActive === false) {
    showReady(launch, '导入 CC Switch', '已读取 ' + models.length + ' 个模型，请点击继续。')
  } else launch(key)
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
function address(list, name, url, expiry, hasOpenAi, hasXai, ticks, primary = false) {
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
    const id = JSON.stringify([root, name, label])
    configActions.set(id, { label, action:k => {
      if (expiry != null && expiry <= Date.now()) return setLive('warn', '线路已过期，请刷新页面。')
      return action(k)
    } })
    text('button', label, actions, primary ? 'btn small primary' : 'btn small').onclick = () => withKey(id)
  }
  if (hasOpenAi) {
    const title = 'CPR · ' + name
    const label = hasXai ? '导入 CC Switch (Codex)' : '导入 CC Switch'
    configButton(label, key => importCodex(title, root, key, expiry), true)
    configButton('复制 Codex 配置', key => copyConfig(codexFullToml(title, root, key)))
  }
  if (hasXai) {
    const title = 'CPR Grok · ' + name
    const label = '导入 CC Switch (Grok)'
    configButton(label, key =>
      importConfig(ccSwitchUrl('grokbuild', title, root, grokModel, key, grokToml(root, key))), true)
    configButton('复制 Grok 配置', key => copyConfig(grokToml(root, key)))
  }
}

function render(data) {
  importVersion++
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
  const lines = Object.values(data.lines)
  text('span', lines.length + ' 条加速线', head, 'el-count num')
  text('p', wechat
    ? '当前在微信内置浏览器中，无法拉起 CC Switch，请点右上角改用电脑系统浏览器打开，或使用下方「复制配置」'
    : 'Codex 模型列表需要 CC Switch v4.0.64 或更新版本。导入后请确认切换，完全退出并重开 ChatGPT。模型有变动时请重新导入。未弹窗可用「复制配置」。', edges, 'el-foot')
  const list = text('div', '', edges, 'el-list')
  if (data.free_base_url) address(list, '免费主站', data.free_base_url, null, hasOpenAi, hasXai, ticks, true)
  for (const line of lines) address(list, line.name, line.public_base_url, line.expires_at_ms, hasOpenAi, hasXai, ticks)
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
