const bridge = window.codexProxyPlugin
const $ = selector => document.querySelector(selector)
const panel = $('#panel')
const entries = Object.entries
const state = { tab: 0, expanded: null, memberSearch: '', priceSearch: '', allPrices: false }
let data = {}
const hour = 3600000
const day = 24 * hour
const date = ms => new Date(ms).toLocaleString()
const usd = value => value == null ? '不限' : '$' + value.toFixed(2)
const pct = value => value == null ? '—' : Number(value.toFixed(2)) + '%'
const timestamp = input => input.value ? new Date(input.value).getTime() : null
function local(ms) {
  if (ms == null) return ''
  return new Date(ms - new Date(ms).getTimezoneOffset() * 60000).toISOString().slice(0, 23)
}
function left(ms) {
  const minutes = Math.ceil((ms - Date.now()) / 60000)
  if (minutes <= 0) return '已到期'
  if (minutes < 60) return minutes + '分钟'
  if (minutes < 1440) return Math.floor(minutes / 60) + '小时' + minutes % 60 + '分'
  return Math.floor(minutes / 1440) + '天' + Math.floor(minutes % 1440 / 60) + '小时'
}

async function api(name, edit) {
  const req = {method: edit ? 'POST' : 'GET', path: 'api/' + name}
  if (edit) {
    req.contentType = 'application/json'
    req.body = new TextEncoder().encode(JSON.stringify(edit)).buffer
  }
  const res = await bridge.request(req)
  if (res.status === 409) throw Error('版本冲突，请刷新后重新编辑。')
  if (res.status !== 200) throw Error('请求失败（' + res.status + '）')
  return JSON.parse(new TextDecoder().decode(res.body))
}
function save(name, id, value) {
  return api(name, {id, version: value.version ?? 0, value})
}
function el(parent, tag, text, cls) {
  const n = document.createElement(tag)
  if (text != null) n.textContent = text
  if (cls) n.className = cls
  parent.append(n)
  return n
}
const row = parent => el(parent, 'div', null, 'row')
const pill = (parent, title, tone = '') => el(parent, 'span', title, 'pill ' + tone)
function btn(parent, title, action, cls) {
  const b = el(parent, 'button', title, cls)
  b.type = 'button'
  b.onclick = async event => {
    event.stopPropagation()
    b.disabled = true
    try { await action() }
    catch (err) { showError(parent, err) }
    finally { b.disabled = false }
  }
  return b
}
function showError(parent, err) {
  const out = parent.closest('form')?.querySelector('[role=alert]') ?? $('#status')
  out.className = 'error'
  out.textContent = err.message
}
function bar(parent, value, label, danger = false) {
  const meter = el(parent, 'div', null, 'meter')
  el(meter, 'small', label)
  const track = el(meter, 'div', null, 'track')
  const fill = el(track, 'div', null, danger ? 'bad' : '')
  requestAnimationFrame(() => { fill.style.width = Math.min(100, Math.max(0, value)) + '%' })
}
function field(parent, title, value, type = 'text') {
  const label = el(parent, 'label', title)
  const select = Array.isArray(type)
  const input = el(label, select ? 'select' : 'input')
  if (select) {
    for (const [key, name] of type) el(input, 'option', name).value = key
    input.required = true
  } else input.type = type
  if (type === 'checkbox') input.checked = Boolean(value)
  else if (value != null) input.value = value
  if (type === 'number' || type === 'datetime-local') input.step = 'any'
  if (type === 'number') input.min = '0'
  return input
}
function advanced(parent) {
  const details = el(parent, 'details')
  el(details, 'summary', '高级选项')
  return details
}
function grid(parent, heads) {
  const table = el(el(parent, 'div', null, 'scroll'), 'table')
  const tr = el(el(table, 'thead'), 'tr')
  for (const head of heads) el(tr, 'th', head)
  return el(table, 'tbody')
}
function actions(form, title, submit, cancel) {
  el(form, 'p').setAttribute('role', 'alert')
  const footer = row(form)
  const b = el(footer, 'button', title, 'primary')
  btn(footer, '取消', cancel)
  form.onsubmit = async e => {
    e.preventDefault()
    b.disabled = true
    try {
      await submit()
      if (form.closest('dialog')) $('dialog').close()
      await load()
    } catch (err) { showError(form, err) }
    finally { b.disabled = false }
  }
}
function modal(title, build, label = '保存') {
  const dialog = $('dialog')
  const form = $('dialog form')
  form.replaceChildren()
  el(form, 'h2', title)
  const submit = build(form)
  actions(form, label, submit, () => dialog.close())
  dialog.showModal()
}
