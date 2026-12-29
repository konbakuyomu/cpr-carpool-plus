const fastModes = {disabled:'禁用', default:'跟随客户端', enabled:'持续开启', timed:'定时'}

function relaxFields(parent, policy, primary) {
  const line = row(parent)
  const end = field(line, '临时不限份额', local(policy.temporary_relax_until_ms), 'datetime-local')
  for (const [label, span] of [['+24小时',day], ['+3天',3 * day]]) {
    btn(line, label, () => { end.value = local(Date.now() + span) })
  }
  btn(line, '本周期重置', () => {
    const times = data.overview.pool_stats[primary()].accounts.map(a => a.reset_at_ms).filter(t => t > Date.now())
    if (!times.length) throw Error('暂无未来重置时间')
    end.value = local(Math.min(...times))
  })
  btn(line, '清除', () => { end.value = '' })
  return end
}

function providerFields(form, provider, pools, policy) {
  const group = el(form, 'fieldset')
  const enabled = field(el(group, 'legend'), provider, !!policy, 'checkbox')
  const fields = row(group)
  const choices = pools.map(([id,p]) => [id,p.display_name])
  const primary = field(fields, '主池', policy?.primary_pool_id, choices)
  const share = field(fields, '份额 %', policy?.share_percent ?? 0, 'number')
  share.required = true
  share.max = '100'
  const owner = field(fields, '车主不限份额', policy?.is_owner, 'checkbox')
  const outside = field(fields, '池外 7 天 USD 上限', policy?.outside_pool_rolling_7d_usd_limit, 'number')
  const relax = relaxFields(group, policy ?? {}, () => primary.value)
  const list = el(group, 'div', null, 'stack')
  const lend = pools.filter(([,p]) => p.allow_backup_lend).map(([id]) => id)
  let order = (policy?.backup_pools ?? []).map(g => g.pool_id).filter(id => lend.includes(id))
  function draw() {
    order = order.filter(id => id !== primary.value)
    list.replaceChildren()
    el(list, 'small', '备用池 · 按借用顺序排列')
    for (const id of [...order, ...lend.filter(k => k !== primary.value && !order.includes(k))]) {
      const item = row(list)
      const i = order.indexOf(id)
      const check = field(item, data.overview.pool_stats[id].display_name, i >= 0, 'checkbox')
      check.onchange = () => {
        if (check.checked) order.push(id)
        else order.splice(i, 1)
        draw()
      }
      if (i < 0) continue
      for (const [title, step] of [['上移',-1],['下移',1]]) {
        btn(item, title, () => {
          order.splice(i, 1)
          order.splice(i + step, 0, id)
          draw()
        }).disabled = i + step < 0 || i + step >= order.length
      }
    }
  }
  primary.onchange = draw
  draw()
  enabled.onchange = () => { group.disabled = !enabled.checked }
  enabled.onchange()
  return () => enabled.checked ? {
    primary_pool_id: primary.value, share_percent: share.valueAsNumber, is_owner: owner.checked,
    temporary_relax_until_ms: timestamp(relax), backup_pools: order.map(pool_id => ({pool_id})),
    outside_pool_rolling_7d_usd_limit: outside.value === '' ? null : outside.valueAsNumber
  } : null
}

function memberFields(form, id, m) {
  const top = row(form)
  const keys = data.overview.unmanaged_keys
  const key = id ? null : field(top, '待纳管密钥', null, keys.map(k => [k.id,k.name + (k.enabled ? '' : ' · 禁用')]))
  const name = field(top, '成员名', m.display_name ?? keys[0]?.name)
  name.required = true
  if (key) key.onchange = () => { name.value = keys[key.selectedIndex].name }
  const enabled = field(top, '启用成员', m.enabled ?? true, 'checkbox')
  const pools = entries(data.overview.pool_stats)
  const providers = new Map()
  for (const provider of new Set(pools.map(([,p]) => p.provider_id))) {
    providers.set(provider, providerFields(form, provider,
      pools.filter(([,p]) => p.provider_id === provider), m.provider_policies?.[provider]))
  }
  const fast = el(form, 'fieldset')
  el(fast, 'legend', 'Fast')
  const line = row(fast)
  const allowed = field(line, '允许 Fast', m.fast_policy?.allowed, 'checkbox')
  const mode = field(line, '模式', m.fast_policy?.mode ?? 'default', entries(fastModes))
  const until = field(line, '截止', local(m.fast_policy?.until_ms), 'datetime-local')
  mode.onchange = () => { until.required = mode.value === 'timed' }
  mode.onchange()
  const quick = row(fast)
  for (const n of [1,2,6,24]) btn(quick, '+' + n + 'h', () => {
    allowed.checked = true
    mode.value = 'timed'
    mode.onchange()
    until.value = local(Date.now() + n * hour)
  })
  const grants = new Map()
  if (entries(data.lines.lines).length) {
    const lines = el(form, 'fieldset')
    el(lines, 'legend', '线路授权')
    for (const [key, config] of entries(data.lines.lines)) {
      grants.set(key, grantFields(lines, config.display_name, m.line_grants?.[key]))
    }
  }
  const subject = field(advanced(form), '独立预算标识', m.budget_subject)
  return () => {
    const provider_policies = {...m.provider_policies}
    for (const [provider, read] of providers) {
      const policy = read()
      if (policy) provider_policies[provider] = policy
      else delete provider_policies[provider]
    }
    const line_grants = {...m.line_grants}
    for (const [key, read] of grants) line_grants[key] = read()
    return save('members', id ?? key.value, {
      ...m, enabled: enabled.checked, display_name: name.value.trim(), provider_policies, line_grants,
      budget_subject: subject.value.trim() || null,
      fast_policy: {allowed: allowed.checked, mode: mode.value, until_ms: mode.value === 'timed' ? timestamp(until) : null}
    })
  }
}

function membersView() {
  const {alerts, member_balances} = data.overview
  if (Object.values(alerts).some(n => n > 0)) {
    const strip = el(panel, 'div', null, 'row alerts')
    for (const [count, label, action] of [
      [alerts.billing_pending_count, '待结算', () => switchTab(3, '#pending')],
      [alerts.missing_price_count, '缺价或待核验', () => { state.priceSearch = ''; switchTab(3, '#prices') }],
      [alerts.unmanaged_key_count, '未纳管密钥', () => modal('纳管成员', form => memberFields(form, null, {}), '保存策略')],
      [alerts.unbound_group_count, '未纳管分组', () => switchTab(1)]
    ]) if (count) btn(strip, label + ' · ' + count, action, 'warn')
  }
  const search = el(panel, 'input')
  search.type = 'search'
  search.placeholder = '搜索成员或池名'
  search.value = state.memberSearch
  const body = grid(panel, ['成员','开通模型与额度','当前余量','加速与 Fast','状态'])
  function draw() {
    body.replaceChildren()
    for (const [id,m] of entries(data.members)) {
      const providers = entries(member_balances[id].providers)
      const names = [m.display_name, ...providers.flatMap(([,p]) => [p.primary_pool_name, ...p.backup_pool_names])]
      if (!names.some(s => s.toLowerCase().includes(state.memberSearch.trim().toLowerCase()))) continue
      const open = state.expanded === id
      const tr = el(body, 'tr', null, open ? 'member open' : 'member')
      tr.onclick = () => { state.expanded = open ? null : id; draw() }
      btn(el(tr, 'td'), (open ? '▾ ' : '▸ ') + m.display_name, tr.onclick, 'name').setAttribute('aria-expanded', open)
      const models = el(tr, 'td')
      const amounts = el(tr, 'td')
      for (const [provider,p] of providers) {
        const group = row(models)
        pill(group, provider, 'info')
        el(group, 'span', p.primary_pool_name + ' · ' + (p.is_owner ? '车主' : pct(p.share_percent)))
        if (p.relax_active) pill(group, '临时不限', 'warn')
        if (p.backup_active) pill(group, '使用备用池', 'warn')
        if (p.remaining_percent == null) el(amounts, 'div', usd(p.remaining_usd))
        else bar(amounts, p.remaining_percent, usd(p.remaining_usd) + ' · ' + pct(p.remaining_percent), p.remaining_usd <= 0)
      }
      const access = row(el(tr, 'td'))
      const f = m.fast_policy
      const active = f.allowed && (f.mode === 'enabled' || f.mode === 'timed' && f.until_ms > Date.now())
      const mode = f.mode === 'timed' ? (active ? left(f.until_ms) : '跟随客户端') : fastModes[f.mode]
      pill(access, 'Fast · ' + (f.allowed ? mode : '未开通'), active ? 'warn' : '')
      for (const [line, grant] of entries(m.line_grants)) {
        if (grant.enabled && data.lines.lines[line]) grantButton(access, id, line, true)
      }
      const status = el(tr, 'td')
      pill(status, m.enabled ? '启用' : '禁用', m.enabled ? 'good' : '')
      if (m.billing_pending.length) pill(status, '待结算', 'error')
      if (open) {
        const cell = el(el(body, 'tr'), 'td', null, 'expanded')
        cell.colSpan = 5
        const form = el(cell, 'form')
        actions(form, '保存策略', memberFields(form, id, m), tr.onclick)
      }
    }
    if (!body.children.length) el(el(body, 'tr'), 'td', '暂无匹配成员').colSpan = 5
  }
  search.oninput = () => { state.memberSearch = search.value; draw() }
  draw()
}
