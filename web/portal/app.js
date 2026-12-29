const el = id => document.getElementById(id)
const page = el('receipt')
el('theme').onclick = () => {
  const root = document.documentElement
  const dark = root.style.colorScheme ? root.style.colorScheme === 'dark' : matchMedia('(prefers-color-scheme: dark)').matches
  root.style.colorScheme = dark ? 'light' : 'dark'
}
function text(tag, value, parent = page) {
  const node = document.createElement(tag)
  node.textContent = value
  parent.append(node)
  return node
}
function row(key, value) {
  const line = text('div','')
  line.className = 'row'
  text('span',key,line)
  text('strong',value,line)
}
const usd = x => x == null ? '不限' : '$' + x.toFixed(2)
function render(data) {
  el('status').textContent = '查询时间　' + new Date().toLocaleString()
  row('快速模式', {disabled:'禁用',enabled:'开启',default:'跟随客户端'}[data.fast])
  for (const [provider,pools] of Object.entries(data.providers)) {
    if (!pools.length) continue
    text('h2',provider + ' · 拼车额度')
    for (const pool of pools) row((pool.is_backup?'备用池 ':'主池 ') + pool.pool_id,usd(pool.remaining_usd))
    row('池外近 7 天已用',usd(pools[0].outside_usd))
    row('池外剩余',usd(pools[0].outside_remaining_usd))
  }
  text('h2','有效线路')
  const lines = Object.values(data.lines)
  if (!lines.length) text('p','暂无有效线路')
  for (const item of lines) row(item.name,item.expires_at_ms == null ? '长期有效' : new Date(item.expires_at_ms).toLocaleString() + ' 到期')
  if (data.new_api || data.budget_error) {
    text('h2','New API 独立预算')
    if (data.budget_error) text('p',data.budget_error)
    else for (const b of data.new_api.rows) row(b.label,b.balance == null ? '暂不可用' : usd(b.balance/data.new_api.unit))
  }
}
async function run(action, options) {
  page.replaceChildren()
  el('status').textContent = '查询中…'
  try {
    const r = await fetch('/carpool-usage/api/' + action,options)
    if (action === 'logout' && r.ok || r.status === 401 && action === 'me') {
      el('status').textContent = '登录后查看额度和线路有效期'
      el('login').hidden = false
      el('logout').hidden = true
      return
    }
    if (!r.ok) throw Error(({401:'认证失败',403:'当前访问未获授权',429:'登录次数过多，请稍后重试',503:'服务暂不可用'})[r.status] || '请求失败')
    if (action === 'login') return run('me')
    el('login').hidden = true
    el('logout').hidden = false
    render(await r.json())
  } catch (e) { el('status').textContent = e.message }
}
el('login').onsubmit = e => {
  e.preventDefault()
  const input = e.target.querySelector('input')
  const key = input.value
  input.value = ''
  if (/\s/.test(key)) { el('status').textContent = '密钥不能包含空白'; return }
  run('login',{method:'POST',headers:{Authorization:'Bearer ' + key}})
}
el('logout').onclick = () => run('logout',{method:'POST'})
run('me')
