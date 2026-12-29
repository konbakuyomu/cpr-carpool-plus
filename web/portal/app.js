const el = id => document.getElementById(id)
const page = el('receipt')
const statusLine = el('status')
const usd = n => n == null ? '不限' : '$' + n.toFixed(2)
let clock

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
function address(name, url, expiry) {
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
  if (data.free_base_url) address('免费主站', data.free_base_url)
  const lines = Object.values(data.lines)
  for (const line of lines) address(line.name, line.public_base_url, line.expires_at_ms)
  if (!data.free_base_url && !lines.length) text('p', '暂无可用地址')
  if (data.new_api || data.budget_error) {
    text('h2', 'New API 独立预算')
    if (data.budget_error) text('p', data.budget_error)
    else for (const b of data.new_api.rows) row(b.label, b.balance == null ? '暂不可用' : usd(b.balance / data.new_api.unit))
  }
}

async function run(action, options) {
  const buttons = document.querySelectorAll('button')
  buttons.forEach(b => { b.disabled = true })
  statusLine.textContent = '查询中…'
  try {
    const r = await fetch('/carpool-usage/api/' + action, options)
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
    if (action === 'login') return await run('me')
    const data = await r.json()
    el('login').hidden = true
    el('logout').hidden = false
    render(data)
  } catch (err) { statusLine.textContent = err.message }
  finally { buttons.forEach(b => { b.disabled = false }) }
}
el('login').onsubmit = e => {
  e.preventDefault()
  const input = e.target.querySelector('input')
  const key = input.value
  input.value = ''
  if (/\s/.test(key)) { statusLine.textContent = '密钥不能包含空白'; return }
  run('login', {method:'POST', headers:{Authorization:'Bearer ' + key}})
}
el('logout').onclick = () => run('logout', {method:'POST'})
run('me')
