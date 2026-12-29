(() => {
const el = id => document.getElementById(id)
const page = el('receipt')
const statusLine = el('status')
const usd = n => n == null ? '不限' : '$' + n.toFixed(2)
let clock
let sessionKey = ''
let keyTimer = 0
const wechat = /MicroMessenger/i.test(navigator.userAgent)
const codexModel = 'gpt-6.2-sol'
const grokModel = 'grok-4.7'

function clearKey() {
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

function withKey(action, label) {
  if (sessionKey) return action(sessionKey)
  page.querySelector('.rekey')?.remove()
  const form = text('form', '', page, 'rekey')
  const fieldLabel = text('label', '为安全起见，请重新输入一次访问密钥以生成配置（仅在当前页面内存使用，不写入存储）', form)
  const input = document.createElement('input')
  input.type = 'password'
  input.autocomplete = 'off'
  input.required = true
  fieldLabel.append(input)
  text('button', '确认并继续', form)
  const cancel = text('button', '取消', form)
  cancel.type = 'button'
  cancel.onclick = () => form.remove()
  form.onsubmit = e => login(e, action, label)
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
function codexLinkToml(name, root, apiKey) {
  const baseUrl = root + '/v1'
  return `model_provider = ${JSON.stringify('custom')}
model = ${JSON.stringify(codexModel)}
review_model = ${JSON.stringify(codexModel)}
model_reasoning_effort = ${JSON.stringify('high')}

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
function ccSwitchUrl(app, name, root, model, apiKey, toml) {
  return 'ccswitch://v1/import?' + new URLSearchParams({
    resource:'provider', app, name, homepage:root, endpoint:root + '/v1',
    apiKey, model, enabled:'true', configFormat:'toml', config:toBase64(toml)
  })
}

function text(tag, value, parent = page, cls) {
  const node = document.createElement(tag)
  node.textContent = value
  if (cls) node.className = cls
  parent.append(node)
  return node
}
function row(title, value) {
  const line = text('div', '', page, 'row')
  text('span', title, line)
  return text('strong', value, line)
}
function meter(percent) {
  const track = text('div', '', page, 'track')
  const fill = text('div', '', track)
  requestAnimationFrame(() => { fill.style.width = percent + '%' })
}
function left(ms) {
  const mins = Math.ceil((ms - Date.now()) / 60000)
  const hours = Math.floor(mins / 60)
  if (hours >= 24) return Math.floor(hours / 24) + '天' + hours % 24 + '小时'
  if (hours) return hours + '小时' + mins % 60 + '分钟'
  return mins + '分钟'
}
function importConfig(url) {
  if (wechat) statusLine.textContent = '微信内置浏览器无法拉起 CC Switch，请使用电脑系统浏览器或复制配置。'
  else if (url.length > 2000) statusLine.textContent = '导入链接较长，可能无法拉起 CC Switch，请尝试复制配置。'
  else statusLine.textContent = '正在拉起 CC Switch…若 2 秒内未弹窗，说明本机未注册 ccswitch:// 协议（Windows 请用官方 .msi 安装版，免安装/Scoop 版请改点「复制配置」）。'
  window.location.href = url
}
async function copyConfig(toml) {
  try {
    await navigator.clipboard.writeText(toml)
    statusLine.textContent = '已复制'
  } catch (err) { statusLine.textContent = err.message }
}
function address(name, url, expiry, hasOpenAi, hasXai, ticks) {
  row(name, expiry == null ? '长期有效' : new Date(expiry).toLocaleString() + ' 到期')
  if (!url) {
    text('small', '暂未配置地址')
    return
  }
  const line = text('div', '', page, 'row')
  text('span', url, line)
  const copy = text('button', '复制', line)
  copy.onclick = async () => {
    try {
      await navigator.clipboard.writeText(url)
      copy.textContent = '已复制'
    } catch { copy.textContent = '复制失败' }
    setTimeout(() => { copy.textContent = '复制' }, 1600)
  }
  const root = normalizeRoot(url)
  if (!root || (expiry != null && expiry <= Date.now()) || (!hasOpenAi && !hasXai)) return
  const actions = text('div', '', page, 'actions')
  if (expiry != null) ticks.push(() => { actions.hidden = expiry <= Date.now() })
  if (hasOpenAi) {
    const title = 'CPR · ' + name
    text('button', '导入 Codex', actions, 'primary').onclick = () => withKey(key =>
      importConfig(ccSwitchUrl('codex', title, root, codexModel, key, codexLinkToml(title, root, key))), '导入 Codex')
    text('button', '复制 Codex 配置', actions).onclick = () => withKey(key =>
      copyConfig(codexFullToml(title, root, key)), '复制 Codex 配置')
  }
  if (hasXai) {
    const title = 'CPR Grok · ' + name
    text('button', '导入 Grok', actions).onclick = () => withKey(key =>
      importConfig(ccSwitchUrl('grokbuild', title, root, grokModel, key, grokToml(root, key))), '导入 Grok')
    text('button', '复制 Grok 配置', actions).onclick = () => withKey(key =>
      copyConfig(grokToml(root, key)), '复制 Grok 配置')
  }
}

function render(data) {
  clearInterval(clock)
  page.replaceChildren()
  el('member').textContent = data.display_name
  statusLine.textContent = '查询于 ' + new Date().toLocaleString()
  const fast = data.fast_policy
  const label = row('Fast 加速', '')
  const ticks = [() => {
    if (fast.effective === 'disabled' || !fast.allowed || fast.mode === 'disabled') label.textContent = '未开通'
    else if (fast.mode === 'enabled') label.textContent = '管理员已持续开启'
    else if (fast.mode === 'timed' && fast.until_ms > Date.now()) label.textContent = '剩余 ' + left(fast.until_ms)
    else label.textContent = fast.effective === 'disabled' ? '禁用' : '标准 · 跟随客户端'
  }]
  if (fast.allowed && fast.mode !== 'disabled' && fast.mode !== 'enabled' && (fast.mode !== 'timed' || fast.until_ms != null)) {
    const actions = text('div', '', page, 'actions')
    for (const [title, minutes] of [['30分钟',30],['1小时',60],['2小时',120],['恢复标准',0]]) {
      const query = minutes ? 'mode=timed&minutes=' + minutes : 'mode=default'
      text('button', title, actions).onclick = () => run('fast?' + query, {method:'POST'})
    }
  }
  for (const [provider,pools] of Object.entries(data.providers)) {
    if (!pools.length) continue
    text('h2', provider + ' · 拼车额度')
    for (const pool of pools) {
      const percent = pool.remaining_percent
      const amount = percent == null ? '' : Number(percent.toFixed(1)) + '% · '
      row((pool.is_backup ? '备用池 · ' : '主池 · ') + pool.pool_name, amount + usd(pool.remaining_usd))
      if (percent != null) meter(percent)
      if (pool.reset_at_ms) {
        const reset = text('small', '')
        ticks.push(() => {
          reset.textContent = pool.reset_at_ms > Date.now() ? left(pool.reset_at_ms) + '后重置' : '已到重置时间'
        })
      }
    }
    const {outside_usd: used, outside_remaining_usd: remaining} = pools[0]
    if (remaining != null) {
      row('池外近 7 天', '已用 ' + usd(used) + ' · 剩余 ' + usd(remaining))
      meter(remaining > 0 ? remaining / (remaining + used) * 100 : 0)
    }
  }
  const tick = () => ticks.forEach(update => update())
  tick()
  clock = setInterval(tick, 1000)
  text('h2', '接口地址')
  text('p', wechat
    ? '当前在微信内置浏览器中，无法拉起 CC Switch，请点右上角改用电脑系统浏览器打开，或使用下方「复制配置」'
    : '一键导入需安装新版 CC Switch（推荐 v4.x，Windows 请用 .msi 安装版，免安装/Scoop 版未注册协议请用「复制配置」）；导入确认框默认勾选立即切换。', page, 'hint')
  const hasOpenAi = (data.providers?.openai?.length ?? 0) > 0
  const hasXai = (data.providers?.xai?.length ?? 0) > 0
  if (data.free_base_url) address('免费主站', data.free_base_url, null, hasOpenAi, hasXai, ticks)
  const lines = Object.values(data.lines)
  for (const line of lines) address(line.name, line.public_base_url, line.expires_at_ms, hasOpenAi, hasXai, ticks)
  if (!data.free_base_url && !lines.length) text('p', '暂无可用地址')
  if (data.new_api || data.budget_error) {
    text('h2', 'New API 独立预算')
    if (data.budget_error) text('p', data.budget_error)
    else for (const b of data.new_api.rows) row(b.label, b.balance == null ? '暂不可用' : usd(b.balance / data.new_api.unit))
  }
}

async function run(action, options, onLogin) {
  if (action === 'logout') clearKey()
  const buttons = document.querySelectorAll('button')
  buttons.forEach(b => { b.disabled = true })
  statusLine.textContent = '查询中…'
  try {
    const r = await fetch('/carpool-usage/api/' + action, options)
    if (r.status === 401) clearKey()
    if ((action === 'logout' && r.ok) || (r.status === 401 && action !== 'login')) {
      clearInterval(clock)
      page.replaceChildren()
      el('member').textContent = '我的用量小票'
      statusLine.textContent = '登录后查看额度和线路有效期'
      el('login').hidden = false
      el('logout').hidden = true
      return
    }
    if (!r.ok) throw Error(({401:'认证失败',403:'当前操作未获授权',409:'策略已更新，请刷新页面',
      429:'登录次数过多，请稍后重试',503:'服务暂不可用'})[r.status] || '请求失败')
    if (action === 'login') return await onLogin()
    const data = await r.json()
    el('login').hidden = true
    el('logout').hidden = false
    render(data)
    return true
  } catch (err) { statusLine.textContent = err.message }
  finally { buttons.forEach(b => { b.disabled = false }) }
}
function showReady(action, label) {
  page.querySelector('.rekey')?.remove()
  const bar = text('div', '', page, 'rekey')
  text('p', '密钥已验证，请点击按钮继续：', bar)
  const actions = text('div', '', bar, 'actions')
  const go = text('button', '立即' + label, actions, 'primary')
  go.type = 'button'
  go.onclick = () => {
    bar.remove()
    if (sessionKey) action(sessionKey)
  }
  const cancel = text('button', '取消', actions)
  cancel.type = 'button'
  cancel.onclick = () => bar.remove()
  page.prepend(bar)
  bar.scrollIntoView({ behavior: 'smooth', block: 'nearest' })
}
function login(e, action, label) {
  e.preventDefault()
  const input = e.target.querySelector('input')
  const key = input.value
  input.value = ''
  if (/\s/.test(key)) { statusLine.textContent = '密钥不能包含空白'; return }
  return run('login', {method:'POST', headers:{Authorization:'Bearer ' + key}}, async () => {
    setKey(key)
    if (await run('me') && action) showReady(action, label || '继续')
  })
}
el('login').onsubmit = login
el('logout').onclick = () => run('logout', {method:'POST'})
run('me')
})()
