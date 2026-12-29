const tiers = ['default','priority','ultrafast','long_fast','long_ultrafast']
const priceKeys = ['input','output','cacheRead','cacheWrite']

function priceEditor(index, price = {}) {
  modal('模型价格覆盖', form => {
    const top = row(form)
    const provider = field(top, '提供方', price.provider_id)
    const model = field(top, '上游模型', price.upstream_model)
    provider.required = model.required = true
    const options = row(form)
    const allowed = price.allowed_service_tiers ?? ['default','priority']
    const choices = tiers.map(t => field(options, t, allowed.includes(t), 'checkbox'))
    const flags = row(form)
    const long = field(flags, '长上下文', price.long_context_supported, 'checkbox')
    const override = price.manual_override
    const manual = field(flags, '启用手动覆盖', !!override, 'checkbox')
    const editor = el(form, 'fieldset', null, 'stack')
    manual.onchange = () => { editor.disabled = !manual.checked }
    manual.onchange()
    const tools = row(editor)
    const multiplier = field(tools, '倍率（倍）', (override?.multiplierBps ?? 10000) / 10000, 'number')
    multiplier.step = '0.0001'
    multiplier.required = true
    const table = grid(editor, ['价格档','输入','输出','缓存读','缓存写'])
    table.className = 'prices'
    const bands = {}
    const names = new Set(['standard','fast','ultrafast','long_standard','long_fast','long_ultrafast',
      ...Object.keys(override?.bands ?? {})])
    for (const name of names) {
      const tr = el(table, 'tr')
      el(tr, 'td', name)
      const inputs = priceKeys.map(k => field(el(tr, 'td'), '', override?.bands[name]?.[k], 'number'))
      bands[name] = inputs
      for (const input of inputs) input.oninput = () => {
        const used = inputs.some(n => n.value !== '')
        for (const n of inputs) n.required = used
      }
    }
    for (const [band, factor] of [['fast',2],['ultrafast',6]]) {
      btn(tools, '按 standard ×' + factor + ' 生成 ' + band, () => {
        if (bands.standard.some(input => !input.value)) throw Error('请先填写 standard 四项价格')
        bands[band].forEach((input, i) => {
          input.value = Number((bands.standard[i].valueAsNumber * factor).toPrecision(15))
          input.oninput()
        })
      })
    }
    return () => {
      const values = {}
      if (manual.checked) {
        for (const [name, inputs] of entries(bands)) {
          if (inputs.some(n => n.value !== '')) values[name] = Object.fromEntries(priceKeys.map((k,i) => [k, inputs[i].value]))
        }
      }
      const rows = data.billing.rows.slice()
      rows[index] = {
        provider_id: provider.value.trim(), upstream_model: model.value.trim(),
        allowed_service_tiers: tiers.filter((_,i) => choices[i].checked),
        long_context_supported: long.checked, price_version: (price.price_version ?? 0) + 1,
        manual_override: manual.checked ? {multiplierBps: Math.round(multiplier.valueAsNumber * 10000), bands: values} : null
      }
      return save('billing', 'matrix', {version: data.billing.version, rows})
    }
  })
}

function settingsView() {
  const pending = entries(data.members).flatMap(([id,m]) => m.billing_pending.map(hold => ({id,m,hold})))
  if (pending.length) {
    el(panel, 'h2', '待结算 · ' + pending.length, 'error').id = 'pending'
    const body = grid(panel, ['成员','拼车池','操作'])
    for (const {id,m,hold} of pending) {
      const tr = el(body, 'tr')
      el(tr, 'td', m.display_name)
      el(tr, 'td', data.overview.pool_stats[hold.pool_id]?.display_name ?? '未命名池')
      btn(el(tr, 'td'), '解除暂停', async () => {
        await api('billing', {id, version:m.version, value:{release:hold}})
        await load()
      })
    }
  }
  const tools = row(panel)
  el(tools, 'h2', '模型价格覆盖').id = 'prices'
  const search = el(tools, 'input')
  search.type = 'search'
  search.placeholder = '搜索提供方或模型'
  search.value = state.priceSearch
  const toggle = btn(tools, '', () => { state.allPrices = !state.allPrices; draw() })
  const rows = data.billing.rows
  btn(tools, '+ 新增价格覆盖', () => priceEditor(rows.length), 'primary')
  const body = grid(panel, ['提供方','上游模型','档位','核验状态','操作'])
  const prices = rows.map((p,index) => {
    const missing = !p.allowed_service_tiers.includes('default') || p.allowed_service_tiers.some(t => !p.covered.includes(t))
    return {p,index,rank: missing ? 0 : p.manual_override ? 1 : 2}
  }).sort((a,b) => a.rank - b.rank)
  function draw() {
    toggle.textContent = state.allPrices ? '仅看异常与覆盖' : '查看全部'
    body.replaceChildren()
    for (const {p,index,rank} of prices) {
      if (!state.allPrices && rank === 2) continue
      if (!(p.provider_id + ' ' + p.upstream_model).toLowerCase().includes(state.priceSearch.trim().toLowerCase())) continue
      const tr = el(body, 'tr')
      pill(el(tr, 'td'), p.provider_id, 'info')
      el(tr, 'td', p.upstream_model)
      el(tr, 'td', p.allowed_service_tiers.join(' · '))
      const status = row(el(tr, 'td'))
      if (!rank) pill(status, p.covered.length ? '缺价' : '待核验', 'error')
      else pill(status, '正常', 'good')
      if (p.manual_override) pill(status, '手动覆盖', 'info')
      btn(el(tr, 'td'), '编辑', () => priceEditor(index, p))
    }
    if (!body.children.length) el(el(body, 'tr'), 'td', '暂无匹配记录').colSpan = 5
  }
  search.oninput = () => { state.priceSearch = search.value; draw() }
  draw()
  el(panel, 'h2', '今日操作记录 · UTC 日界')
  const log = grid(panel, ['时间','动作','对象','版本号'])
  for (const entry of data.audit.entries.slice().reverse()) {
    const tr = el(log, 'tr')
    for (const v of [date(entry.at), entry.action, entry.target_name, entry.version]) el(tr, 'td', v)
  }
}
