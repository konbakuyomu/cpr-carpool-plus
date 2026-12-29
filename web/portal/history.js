(() => {
'use strict'
const $ = id => document.getElementById(id)
const all = selector => [...document.querySelectorAll(selector)]
const num = n => n.toLocaleString('zh-CN')
const pct = n => n == null ? '—' : (100 * n).toFixed(1) + '%'
const money = (n, digits = 2) => n == null ? '—' : n > 0 && n < .005 && digits === 2 ? '<$0.01' : '$' + n.toFixed(digits)
const pad = n => String(n).padStart(2, '0')
const hour = 3600000
const day = 24 * hour
const offset = new Date().getTimezoneOffset()
const zone = offset === -480 ? '北京时间' : '本机时间 UTC' + (offset > 0 ? '−' : '+') + pad(Math.floor(Math.abs(offset) / 60)) + ':' + pad(Math.abs(offset) % 60)
const local = ms => new Date(ms - offset * 60000).toISOString()
const ymd = ms => local(ms).slice(0, 10)
const hm = ms => local(ms).slice(11, 16)
const weekday = date => '周' + '日一二三四五六'[new Date(date).getUTCDay()]
const cache = new Map()
let controller
let active = 'stats'
let range = 'today'
let metric = 'cost'
let ledgerView = 'list'
let filter = 'all'
let trend

function add(parent, tag, cls = '', value = '') {
  const node = document.createElement(tag)
  if (cls) node.className = cls
  node.textContent = value
  parent.append(node)
  return node
}
function svg(parent, tag, attrs) {
  const node = document.createElementNS('http://www.w3.org/2000/svg', tag)
  for (const [name, value] of Object.entries(attrs)) node.setAttribute(name, value)
  parent.append(node)
  return node
}
function compact(n) {
  for (const [unit, suffix] of [[1e9,'B'], [1e6,'M'], [1e3,'K']]) {
    if (n >= unit - unit / 20000) return (n / unit).toFixed(1) + suffix
  }
  return num(n)
}
function token(parent, n) {
  const b = add(parent, 'button', 'exact-token num', compact(n))
  b.title = num(n)
  b.setAttribute('aria-label', b.title + ' Tokens，切换精确值')
  b.setAttribute('aria-pressed', 'false')
  b.onclick = () => {
    const exact = b.getAttribute('aria-pressed') !== 'true'
    b.setAttribute('aria-pressed', exact)
    b.textContent = exact ? b.title : compact(n)
  }
}
function figure(list, title, value = '', cls = 'num') {
  const box = add(list, 'div')
  add(box, 'dt', '', title)
  return add(box, 'dd', cls, value)
}
function modelTable(parent, models) {
  parent.replaceChildren()
  if (!models.length) return add(parent, 'p', 'roll-scope', '暂无调用')
  const table = add(parent, 'table', 'model-table')
  table.setAttribute('aria-label', '按模型拆解')
  const head = add(add(table, 'thead'), 'tr')
  for (const label of ['模型 / 费用占比', '费用', '调用', 'Tokens']) add(head, 'th', '', label)
  const body = add(table, 'tbody')
  for (const m of models) {
    const row = add(body, 'tr')
    const name = add(add(row, 'td'), 'span', 'model-name', m.model)
    add(name, 'span', 'model-share num', pct(m.cost_share))
    add(name, 'span', 'share-track').style.setProperty('--share', m.cost_share * 100 + '%')
    add(row, 'td', 'num', money(m.cost))
    add(row, 'td', 'num', num(m.calls))
    token(add(row, 'td'), m.total_tokens)
  }
}

async function request(endpoint, params, status, loading, render, button) {
  const { signal } = controller
  const url = '/carpool-usage/api/' + endpoint + '?' + new URLSearchParams(params)
  if (button) button.disabled = true
  status.textContent = loading
  try {
    let entry = cache.get(url)
    if (!entry || Date.now() - entry.time >= 60000) {
      const response = await fetch(url, { signal })
      if (signal.aborted) return
      if (response.status === 401) {
        document.dispatchEvent(new CustomEvent('cpr:unauthorized'))
        return
      }
      if (!response.ok) throw Error('HTTP ' + response.status + ' ' + await response.text())
      const data = await response.json()
      if (signal.aborted) return
      entry = { time: Date.now(), data }
      cache.set(url, entry)
    }
    status.textContent = ''
    render(entry.data)
  } catch (error) {
    if (!signal.aborted) status.textContent = error.message
  } finally {
    if (button && !signal.aborted) button.disabled = false
  }
}

function summary(s) {
  const root = $('statsSummary')
  const open = root.querySelector('details')?.open
  root.replaceChildren()
  const totals = add(root, 'dl', 'stats-totals')
  const cost = figure(totals, '费用', money(s.cost), 'num amount')
  if (s.billing_pending) add(cost.parentNode, 'small', 'pending', '待核算 ' + num(s.billing_pending))
  const calls = figure(totals, '调用', num(s.calls))
  const extra = []
  if (s.failed) extra.push('失败 ' + num(s.failed))
  if (s.cancelled) extra.push('取消 ' + num(s.cancelled))
  if (extra.length) add(calls.parentNode, 'small', '', extra.join(' · '))
  token(figure(totals, 'Tokens'), s.total_tokens)
  const rate = figure(totals, '缓存命中率', pct(s.cache_hit_rate))
  if (s.cache_hit_rate != null) add(add(rate, 'span', 'meter'), 'span').style.setProperty('--p', s.cache_hit_rate * 100 + '%')
  const fold = add(root, 'details', 'token-fold')
  fold.open = !!open
  add(fold, 'summary', '', 'Token 构成')
  const parts = add(fold, 'dl', 'token-parts')
  token(figure(parts, '新增输入（未缓存）'), s.uncached_input)
  const output = figure(parts, '输出（含思考）')
  token(output, s.output_tokens)
  if (s.reasoning_tokens) token(add(output, 'small', '', '其中思考 '), s.reasoning_tokens)
  token(figure(parts, '缓存命中'), s.cache_read)
  token(figure(parts, '缓存写入'), s.cache_creation)
  figure(parts, '成功率', s.success_rate == null ? '—' : (s.success_rate * 100).toFixed(2) + '%')
}

function chart() {
  const { buckets, bucket_seconds } = trend
  const daily = bucket_seconds === 86400
  const n = buckets.length
  const plot = $('statsPlot')
  plot.replaceChildren()
  $('statsAxis').replaceChildren()
  const values = buckets.map(b => b[metric])
  const peak = Math.max(...values)
  const label = i => daily ? ymd(buckets[i].start * 1000).slice(5) : hm(buckets[i].start * 1000)
  const amount = metric === 'cost' ? money(peak) : metric === 'calls' ? num(peak) : compact(peak)
  $('statsTitle').textContent = document.querySelector('[data-stats-range][aria-pressed="true"]').textContent + (daily ? ' · 每天' : ' · 每小时')
  $('statsPeak').textContent = peak ? '峰值 ' + amount + ' · ' + label(values.indexOf(peak)) : '暂无数据'
  const graph = svg(plot, 'svg', {viewBox:'0 0 ' + n * 10 + ' 100', preserveAspectRatio:'none', 'aria-hidden':true})
  const bars = values.map((v, i) => {
    const height = v ? Math.max(2, v / peak * 100) : 1
    return svg(graph, 'rect', {x:i * 10 + 1.5, y:100 - height, width:7, height, class:v ? '' : 'is-zero'})
  })
  for (const i of new Set([0, Math.round((n - 1) / 3), Math.round((n - 1) * 2 / 3), n - 1])) {
    add($('statsAxis'), 'span', '', label(i))
  }
  let index
  function select(i) {
    bars[index]?.classList.remove('is-active')
    index = Math.min(n - 1, Math.max(0, i))
    bars[index].classList.add('is-active')
    plot.classList.add('is-scrubbing')
    const b = buckets[index]
    const parts = [ymd(b.start * 1000)]
    if (!daily) parts.push(label(index) + '–' + (index === n - 1 ? '现在' : hm(b.end * 1000)))
    parts.push(money(b.cost), '调用 ' + num(b.calls), num(b.total_tokens) + ' Tokens')
    if (b.failed) parts.push('失败 ' + b.failed)
    if (b.billing_pending) parts.push('待核算 ' + b.billing_pending)
    $('statsTip').textContent = parts.join(' · ')
  }
  function clear() {
    bars[index]?.classList.remove('is-active')
    index = -1
    plot.classList.remove('is-scrubbing')
    $('statsTip').textContent = ''
  }
  clear()
  plot.onpointermove = plot.onpointerdown = e => {
    const box = plot.getBoundingClientRect()
    select(Math.floor((e.clientX - box.left) / box.width * n))
  }
  plot.onpointerleave = e => { if (e.pointerType === 'mouse') clear() }
  plot.onblur = clear
  plot.onkeydown = e => {
    const next = {ArrowLeft:index < 0 ? n - 1 : index - 1, ArrowRight:index + 1, Home:0, End:n - 1}[e.key]
    if (next == null) return
    e.preventDefault()
    select(next)
  }
}

function loadStats() {
  $('statsZone').textContent = zone
  $('statsUpdated').textContent = ''
  $('statsBody').classList.add('hidden')
  request('stats', { range, tz_offset:offset }, $('statsStatus'), '正在读取用量…', data => {
    trend = data.trend
    summary(data.summary)
    chart()
    modelTable($('statsModels'), data.models)
    $('statsUpdated').textContent = hm(data.generated_at_ms) + ' 更新'
    $('statsBody').classList.remove('hidden')
  })
}

function filterDays() {
  for (const row of all('#ledgerDays [data-zero]')) {
    row.hidden = $('hideZeroDays').checked
    if (row.nextElementSibling?.classList.contains('day-models')) row.nextElementSibling.hidden = row.hidden
  }
}
function ledgerRow(d) {
  const row = add($('ledgerDays'), 'tr')
  if (d.cost === 0 && d.calls === 0) row.dataset.zero = ''
  const date = add(row, 'td', 'num')
  const title = d.calls ? add(date, 'button', '', d.day) : date
  if (!d.calls) date.textContent = d.day
  add(title, 'small', '', ' ' + weekday(d.day))
  add(row, 'td', 'num', money(d.cost))
  const calls = add(row, 'td', 'num', num(d.calls))
  if (d.failed) add(calls, 'small', '', ' 失败 ' + d.failed)
  token(add(row, 'td'), d.total_tokens)
  add(row, 'td', 'num', pct(d.cache_hit_rate))
  if (!d.calls) return
  row.dataset.day = d.day
  title.setAttribute('aria-expanded', false)
  row.onclick = e => {
    if (e.target.closest('.exact-token')) return
    const open = title.getAttribute('aria-expanded') === 'true'
    title.setAttribute('aria-expanded', !open)
    if (open) return row.nextElementSibling.remove()
    const detail = document.createElement('tr')
    detail.className = 'day-models'
    row.after(detail)
    const cell = add(detail, 'td')
    cell.colSpan = 5
    cell.setAttribute('role', 'status')
    request('ledger', {day:d.day, tz_offset:offset}, cell, '正在读取模型…', data => modelTable(cell, data.models))
  }
}
function loadLedger(before) {
  const more = $('ledgerMore')
  const params = {tz_offset:offset, limit:90}
  if (before) params.before = before
  else {
    $('ledgerDays').replaceChildren()
    more.classList.add('hidden')
  }
  request('ledger', params, $('ledgerStatus'), '正在读取账本…', data => {
    if (!before) {
      $('ledgerSpan').textContent = data.earliest_day ? '自 ' + data.earliest_day + ' 起共 ' + data.total_days + ' 天' : '暂无记录'
      $('ledgerZone').textContent = ' · ' + zone
    }
    data.days.forEach(ledgerRow)
    filterDays()
    more.classList.toggle('hidden', !data.has_more)
    more.onclick = () => loadLedger(data.next_before)
  }, more)
}

function grid(parent, cls, row, column, text = '') {
  const node = add(parent, 'span', cls, text)
  node.style.gridRow = row
  node.style.gridColumn = column
  return node
}
function heatScale(id, values) {
  const sorted = values.filter(v => v > 0).sort((a, b) => a - b)
  const top = sorted.length ? sorted[Math.floor((sorted.length - 1) * .95)] : 0
  const box = $(id)
  box.replaceChildren()
  const legend = add(box, 'span', 'heat-legend')
  add(legend, 'b', '', '少')
  for (let level = 0; level <= 4; level++) {
    const mark = add(legend, 'i', 'hc')
    mark.dataset.l = level
    mark.title = level === 0 ? '无' : level === 4 ? money(top * .75) + ' 以上' : '少于 ' + money(top * level / 4)
  }
  add(legend, 'b', '', '多')
  return v => v ? Math.min(4, 1 + Math.floor(v * 4 / top)) : 0
}
function inspectHeat(root, index, describe, steps) {
  const cells = [...root.querySelectorAll('.hc')]
  function select(i) {
    document.querySelector('#activity .is-active')?.classList.remove('is-active')
    index = Math.max(0, Math.min(i, cells.length - 1))
    cells[index].classList.add('is-active')
    $('heatTip').textContent = describe(index)
  }
  root.onpointerover = root.onclick = e => {
    if (e.target.dataset.index != null) select(Number(e.target.dataset.index))
  }
  root.onfocus = () => select(index)
  root.onkeydown = e => {
    if (!(e.key in steps)) return
    e.preventDefault()
    select(index + steps[e.key])
  }
}
function activity({hours, days, hours_start_ms:start, days_start_ms:first}) {
  const week = $('weekHeat')
  const cal = $('calHeat')
  const facts = $('actFacts')
  for (const node of [week, cal, facts]) node.replaceChildren()
  $('activityScope').textContent = zone + ' · 只统计已知美元费用，待核算的不计'
  const current = Math.min(167, Math.floor((Date.now() - start) / hour))
  const hourLevel = heatScale('weekLegend', hours)
  const dayLevel = heatScale('calLegend', days)
  const sum = values => values.reduce((a, b) => a + b, 0)
  const profile = Array(24).fill(0)
  hours.forEach((cost, i) => { profile[i % 24] += cost })
  const peak = Math.max(...profile)
  const spans = profile.map((v, h) => v + profile[(h + 1) % 24] + profile[(h + 2) % 24])
  const busy = spans.indexOf(Math.max(...spans))
  grid(week, 'wh-note', 1, 1, '各小时合计')
  profile.forEach((v, h) => {
    const highlight = peak && (h - busy + 24) % 24 < 3
    const bar = grid(week, highlight ? 'wh-prof is-busy' : 'wh-prof', 1, h + 2)
    add(bar, 'i').style.height = (v ? Math.max(4, v * 100 / peak) : 0) + '%'
    if (h % 3 === 0) grid(week, h % 6 ? 'wh-axis num is-minor' : 'wh-axis num', 9, (h + 2) + ' / span 3', h || '0 时')
  })
  for (let r = 0; r < 7; r++) {
    const date = ymd(start + r * day)
    const label = r === 6 ? '今天' : r === 5 ? '昨天' : weekday(date)
    const name = grid(week, r === 6 ? 'wh-day is-today' : 'wh-day', r + 2, 1, label)
    add(name, 'span', 'wh-date num', ' ' + date.slice(5).replace('-', '/'))
    const total = sum(hours.slice(r * 24, (r + 1) * 24))
    grid(week, total ? 'wh-total num' : 'wh-total num is-zero', r + 2, 26, total ? money(total) : '—')
  }
  hours.forEach((v, i) => {
    const cell = grid(week, i > current ? 'hc is-future' : 'hc', Math.floor(i / 24) + 2, i % 24 + 2)
    cell.dataset.l = hourLevel(v)
    cell.dataset.index = i
  })
  function readHour(i) {
    const at = start + i * hour
    return ymd(at) + ' ' + hm(at) + '–' + hm(at + hour) + ' · ' +
      (i > current ? '还没到' : money(hours[i]) + (i === current ? '（进行中）' : ''))
  }
  inspectHeat(week, current, readHour, {ArrowLeft:-1, ArrowRight:1, ArrowUp:-24, ArrowDown:24})
  $('heatTip').textContent = '现在 · ' + readHour(current) + '。指向或点按格子看金额。'

  for (const [i, text] of [...'一三五日'].entries()) grid(cal, 'cal-wd', i * 2 + 2, 1, text)
  let lastLabel = -3
  days.forEach((v, i) => {
    const w = Math.floor(i / 7)
    const date = ymd(first + i * day)
    if ((i === 0 || date.endsWith('-01')) && w - lastLabel >= 3) {
      grid(cal, 'cal-m', 1, w + 2, Number(date.slice(5, 7)) + '月')
      lastLabel = w
    }
    const cell = grid(cal, 'hc', i % 7 + 2, w + 2)
    cell.dataset.l = dayLevel(v)
    cell.dataset.index = i
  })
  inspectHeat(cal, days.length - 1, i => {
    const date = ymd(first + i * day)
    return date + ' ' + weekday(date) + ' · ' + money(days[i])
  }, {ArrowLeft:-7, ArrowRight:7, ArrowUp:-1, ArrowDown:1})

  function fact(title, value, note) {
    const main = figure(facts, title, value, 'act-fig num')
    add(main.parentNode, 'dd', 'act-sub num', note)
  }
  const max = Math.max(...days)
  const best = ymd(first + days.indexOf(max) * day)
  fact('今天', money(days.at(-1)), '昨天 ' + money(days.at(-2)))
  fact('最常用的时段', peak ? busy + '–' + ((busy + 3) % 24 || 24) + ' 点' : '—',
    peak ? '占近 7 天花费的 ' + pct(spans[busy] / sum(hours)) : '近 7 天没有花费')
  fact('近 13 周', money(sum(days)), days.filter(v => v > 0).length + ' 天有用量')
  fact('花得最多的一天', max ? money(max) : '—', max ? best.slice(5) + ' ' + weekday(best) : '')
  $('activity').classList.remove('hidden')
}

function facts(parent, entries) {
  const dl = add(parent, 'dl', 'facts')
  for (const [label, value] of entries) {
    add(dl, 'dt', '', label)
    add(dl, 'dd', 'num', value ?? '—')
  }
}
function details(parent, item, amount, outcome) {
  const u = item.usage
  const calc = add(parent, 'div', 'calc')
  const uncached = Math.max(0, u.input_tokens - u.cached_input_tokens - u.cache_write_input_tokens)
  for (const [name, count] of [['新增输入（未缓存）', uncached], ['缓存命中', u.cached_input_tokens],
    ['缓存写入', u.cache_write_input_tokens], ['输出（含思考）', u.output_tokens]]) {
    const row = add(calc, 'div', 'calc-row')
    add(row, 'span', 'calc-label', name)
    add(row, 'span', 'calc-qty num', num(count))
    add(row, 'span', 'calc-amt', 'Tokens')
  }
  add(calc, 'div', 'calc-note num', '其中思考 ' + num(u.reasoning_output_tokens))
  const total = add(calc, 'div', 'calc-total')
  add(total, 'span', '', '合计 ' + num(u.total_tokens) + ' Tokens')
  add(total, 'span', 'num', amount)
  facts(parent, [['状态', outcome], ['提供方', item.provider], ['请求模型', item.requested_model],
    ['实际模型', item.model], ['耗时', item.latency_ms == null ? null : item.latency_ms + ' ms']])
  const tech = add(parent, 'details', 'tech-fold')
  add(tech, 'summary', '', '技术详情')
  facts(tech, [['请求 ID', item.id], ['开始时间', local(item.started_at_ms).slice(0, 23).replace('T', ' ')],
    ['完成时间', item.completed_at_ms == null ? null : local(item.completed_at_ms).slice(0, 23).replace('T', ' ')],
    ['端点', item.endpoint], ['协议', item.protocol], ['操作', item.operation], ['传输', item.transport],
    ['服务档位', item.service_tier], ['思考强度', item.reasoning_effort], ['请求类型', item.request_kind], ['费用来源', item.cost_source]])
  if (item.billing_pending) add(parent, 'p', 'pending-note', '本次调用费用待核算。')
}
function line(item) {
  const li = add($('lines'), 'li', item.failed ? 'line is-failed' : 'line')
  const main = add(li, 'button', 'line-main')
  main.setAttribute('aria-expanded', false)
  add(main, 'span', 'line-time num', local(item.started_at_ms).slice(11, 19))
  const what = add(main, 'span', 'line-what')
  add(what, 'span', 'line-model', item.model || item.requested_model || '未知模型')
  const outcome = {succeeded:'成功', failed:'失败', incomplete:'未完成', cancelled:'已取消'}[item.outcome]
  if (item.failed) add(what, 'b', 'line-fail', outcome)
  if (item.outcome === 'cancelled') add(what, 'b', 'line-meta', outcome)
  const meta = [item.reasoning_effort, item.service_tier].filter(Boolean).join(' · ')
  if (meta) add(what, 'span', 'line-meta', meta)
  const cost = add(main, 'span', 'line-cost')
  const amount = item.billing_pending ? '待核算' : money(item.cost, 4)
  if (item.billing_pending) add(cost, 'b', 'stamp stamp-pending', amount)
  else add(cost, 'span', item.cost ? 'line-amt num' : 'line-amt num is-zero', amount)
  const u = item.usage
  const sub = [compact(u.total_tokens) + ' tok']
  if (u.input_tokens) sub.push('缓存 ' + pct(u.cached_input_tokens / u.input_tokens))
  if (item.latency_ms != null) sub.push(num(item.latency_ms) + ' ms')
  add(main, 'span', 'line-sub num', sub.join(' · '))
  svg(svg(main, 'svg', {class:'line-chev', viewBox:'0 0 16 16', 'aria-hidden':true}), 'path', {d:'M4 6.25l4 4 4-4'})
  main.onclick = () => {
    const open = li.classList.toggle('is-open')
    main.setAttribute('aria-expanded', open)
    if (open) details(add(li, 'div', 'line-detail'), item, amount, outcome)
    else li.lastElementChild.remove()
  }
}

function loadRecords(cursor) {
  const list = $('lines')
  const foot = $('rollFoot')
  const select = $('modelFilter')
  const params = {filter, model:select.value}
  if (cursor) Object.assign(params, cursor)
  else {
    list.replaceChildren()
    foot.replaceChildren()
    $('rollScope').textContent = $('failedCount').textContent = ''
  }
  request('records', params, $('rollNotice'), '正在读取明细…', data => {
    const known = new Set([...select.options].map(o => o.value))
    for (const model of data.models) {
      if (!known.has(model)) add(select, 'option', '', model).value = model
    }
    let date = list.lastElementChild?.dataset.date
    for (const item of data.items) {
      const next = ymd(item.started_at_ms)
      if (date !== next) {
        date = next
        add(add(list, 'li', 'day'), 'h3', '', date + ' ' + weekday(date))
      }
      line(item)
      list.lastElementChild.dataset.date = date
    }
    const count = list.querySelectorAll('.line').length
    const failures = list.querySelectorAll('.is-failed').length
    $('failedCount').textContent = failures ? num(failures) : ''
    $('rollScope').textContent = '近 ' + data.scanned_days + ' 天 · ' + num(count) + (data.has_more ? '+' : '') + ' 条请求'
    if (!count) add(list, 'li', 'empty', '暂无符合条件的记录')
    foot.replaceChildren()
    if (data.has_more) {
      add(foot, 'button', 'btn small', '加载更早的记录').onclick = () =>
        loadRecords({before_ms:data.next_before_ms, before_id:data.next_before_id})
    } else add(foot, 'span', 'roll-end', '以下空白')
  }, foot.querySelector('button'))
}

const tabs = all('[data-tab]')
function panels() {
  for (const tab of tabs) {
    const selected = tab.dataset.tab === active
    tab.setAttribute('aria-selected', selected)
    tab.tabIndex = selected ? 0 : -1
    $(tab.dataset.tab).hidden = !selected
  }
  const list = ledgerView === 'list'
  $('ledgerList').hidden = $('zeroOption').hidden = !list
  $('heatStatus').hidden = list
  $('activity').classList.add('hidden')
}
function load() {
  controller?.abort()
  controller = new AbortController()
  for (const [url, entry] of cache) {
    if (Date.now() - entry.time >= 60000) cache.delete(url)
  }
  panels()
  if (active === 'stats') loadStats()
  else if (active === 'roll') loadRecords()
  else {
    $('ledgerZone').textContent = $('ledgerSpan').textContent = ''
    if (ledgerView === 'list') loadLedger()
    else request('heatmap', {tz_offset:offset}, $('heatStatus'), '正在读取热力图…', activity)
  }
}
tabs.forEach((tab, i) => {
  tab.onclick = () => {
    if (active === tab.dataset.tab) return
    active = tab.dataset.tab
    load()
  }
  tab.onkeydown = e => {
    const next = {ArrowLeft:(i + 2) % 3, ArrowRight:(i + 1) % 3, Home:0, End:2}[e.key]
    if (next == null) return
    e.preventDefault()
    tabs[next].click()
    tabs[next].focus()
  }
})
function buttons(selector, key, change) {
  const group = all(selector)
  for (const b of group) b.onclick = () => {
    if (b.getAttribute('aria-pressed') === 'true') return
    for (const other of group) other.setAttribute('aria-pressed', b === other)
    change(b.dataset[key])
  }
}
buttons('[data-stats-range]', 'statsRange', value => { range = value; load() })
buttons('[data-stats-metric]', 'statsMetric', value => { metric = value; chart() })
buttons('[data-ledger-view]', 'ledgerView', value => { ledgerView = value; load() })
buttons('[data-filter]', 'filter', value => { filter = value; load() })
$('modelFilter').onchange = load
$('hideZeroDays').onchange = filterDays
$('scopeButton').onclick = () => {
  $('historyScope').hidden = !$('historyScope').hidden
  $('scopeButton').setAttribute('aria-expanded', !$('historyScope').hidden)
}

function clearHistory() {
  controller?.abort()
  cache.clear()
  trend = null
  for (const id of ['statsSummary','statsModels','statsPlot','statsAxis','ledgerDays','weekHeat','calHeat',
    'weekLegend','calLegend','actFacts','lines','rollFoot','statsTitle','statsPeak','statsTip','statsUpdated',
    'statsStatus','ledgerSpan','ledgerStatus','heatStatus','heatTip','rollScope','failedCount','rollNotice']) {
    $(id).replaceChildren()
  }
  for (const node of [$('statsPlot'), $('weekHeat'), $('calHeat')]) {
    node.onkeydown = node.onfocus = node.onblur = node.onclick = null
    node.onpointermove = node.onpointerover = node.onpointerdown = node.onpointerleave = null
  }
  $('ledgerMore').onclick = null
  $('modelFilter').replaceChildren()
  add($('modelFilter'), 'option', '', '全部模型').value = ''
}
document.addEventListener('cpr:logout', clearHistory)
document.addEventListener('cpr:auth', e => {
  if (e.detail.force) cache.clear()
  else clearHistory()
  load()
})
})()
