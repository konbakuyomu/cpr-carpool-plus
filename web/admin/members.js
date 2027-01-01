const fastModes = {disabled:'禁用', default:'跟随客户端', enabled:'持续开启', timed:'定时开启'}

function memberFields(form, id, m, cancel) {
  const top = row(form)
  const hostName = m.version == null ? m.display_name : data.overview.member_balances[id].host_name
  const name = field(top, '成员名', m.display_name)
  name.required = true
  const sync = btn(top, '同步 CPR 名称', () => { name.value = hostName; name.oninput() })
  name.oninput = () => { sync.hidden = !hostName || hostName === name.value }
  name.oninput()
  const enabled = field(top, '启用成员', m.enabled ?? true, 'checkbox')
  let isOwner = m.is_owner === true
  const badge = pill(top, '车主身份', 'info')
  const pools = data.overview.pool_stats
  const allocations = m.pool_allocations.map(a => ({...a}))
  const group = el(form, 'fieldset')
  el(group, 'legend', '所属拼车池')
  const list = el(group, 'div', null, 'stack')
  function drawPools() {
    list.replaceChildren()
    badge.hidden = !isOwner
    for (const [i,a] of allocations.entries()) {
      const pool = pools[a.pool_id]
      const item = row(list)
      el(item, 'strong', pool.display_name)
      pill(item, pool.provider_id, 'info')
      if (pool.metering_mode === 'unlimited' || isOwner) {
        el(item, 'span', pool.metering_mode === 'unlimited' ? '不限额' : '车主不限份额')
      } else {
        const share = field(item, '份额 %', a.share_percent, 'number')
        share.required = true
        share.max = '100'
        share.oninput = () => { a.share_percent = share.value === '' ? null : share.valueAsNumber }
      }
      btn(item, '移除', () => { allocations.splice(i, 1); drawPools() }, 'quiet error')
    }
    const choices = entries(pools).filter(([key]) => !allocations.some(a => a.pool_id === key))
    if (choices.length) {
      const add = row(list)
      const choice = field(add, '+ 添加拼车池', null, choices.map(([key,p]) => [key, p.display_name + ' · ' + p.provider_id]))
      btn(add, '添加', () => {
        allocations.push({pool_id: choice.value, share_percent: 0})
        drawPools()
      })
    }
  }
  drawPools()
  const fast = el(form, 'fieldset')
  el(fast, 'legend', 'Fast 策略')
  const line = row(fast)
  const mode = field(line, '', m.fast_policy?.mode ?? 'disabled', entries(fastModes))
  mode.setAttribute('aria-label', 'Fast 策略')
  const until = field(line, '截止', local(m.fast_policy?.until_ms), 'datetime-local')
  mode.onchange = () => {
    until.required = mode.value === 'timed'
    until.parentElement.hidden = until.disabled = !until.required
  }
  mode.onchange()
  const grants = new Map()
  if (entries(data.lines.lines).length) {
    const lines = el(form, 'fieldset')
    el(lines, 'legend', '加速线路')
    for (const [key, config] of entries(data.lines.lines)) {
      grants.set(key, grantFields(lines, config.display_name, m.line_grants?.[key]))
    }
  }
  const hint = el(form, 'small')
  const footer = actions(form, '保存策略', async () => {
    const line_grants = {...m.line_grants}
    for (const [key, read] of grants) line_grants[key] = read()
    await save('members', id, {
      ...m, enabled: enabled.checked, display_name: name.value.trim(), is_owner: isOwner,
      pool_allocations: allocations, line_grants,
      fast_policy: {allowed: mode.value !== 'disabled', mode: mode.value, until_ms: mode.value === 'timed' ? timestamp(until) : null}
    })
    state.expanded = null
  }, cancel)
  const ownerLabel = () => isOwner ? '取消车主身份' : '设为车主'
  const owner = btn(footer, ownerLabel(), () => {
    if (list.querySelector(':invalid')) return form.reportValidity()
    isOwner = !isOwner
    owner.textContent = ownerLabel()
    hint.textContent = isOwner ? '保存后，车主可使用各池全部可用余量。' : '保存后，按各池填写的份额计量。'
    drawPools()
  }, 'quiet owner')
  if (m.version != null) btn(footer, '移除拼车策略', () => removeMember(id, m), 'quiet error')
}

function removeMember(id, m) {
  modal('移除拼车策略', form => {
    el(form, 'p', '确认移除「' + m.display_name + '」的拼车策略和线路授权？此操作不会删除 CPR 密钥。')
    return async () => {
      await api('members', {id, version: m.version, value: {delete: true}})
      state.expanded = null
    }
  }, '确认移除')
}

function pendingDialog() {
  modal('近 7 天未计价提醒', form => {
    el(form, 'p', '不阻断正常请求，请在 CPR「系统设置 → 模型定价」补充对应模型价格')
    const body = grid(form, ['成员','拼车池','模型','次数','最近时间','示例请求'])
    for (const alert of data.overview.unpriced_alerts) {
      const tr = el(body, 'tr')
      el(tr, 'td', alert.member_name)
      el(tr, 'td', alert.pool_name)
      el(tr, 'td', alert.model ?? '—')
      el(tr, 'td', alert.count, 'num')
      el(tr, 'td', date(alert.last_at_ms))
      el(tr, 'td', alert.sample_request_id, 'num')
    }
  })
}

// The policy and overview requests can finish on opposite sides of a key change.
function currentMembers() {
  return entries(data.members).filter(([id]) => data.overview.member_balances[id]?.host_exists)
}

function deletedMembersDialog() {
  modal('已删除 · 近 7 天用量', form => {
    el(form, 'p', '这些密钥已在 CPR 删除，不再占用成员份额。同名新密钥单独计量。')
    for (const [id, member] of entries(data.overview.member_balances)) {
      if (member.host_exists !== false) continue
      const card = el(form, 'article')
      const title = el(card, 'header')
      el(title, 'h3', member.display_name, 'grow')
      el(title, 'small', '成员 ID · …' + id.slice(-8), 'num')
      if (!member.pools.length) el(card, 'small', '未分配拼车池')
      for (const p of member.pools) {
        const line = row(card)
        pill(line, p.provider_id, 'info')
        el(line, 'strong', p.pool_name, 'grow')
        const usage = p.recent_usage
        if (!usage?.count) {
          el(line, 'small', usage ? '近 7 天无记录' : '暂无用量数据')
          continue
        }
        el(line, 'span', usage.count + ' 次请求 · 已计价 ' + usd(usage.priced_usd), 'num')
        el(card, 'small', '最近请求 ' + date(usage.last_at_ms))
        for (const item of usage.unpriced) {
          el(card, 'small', '未计价 ' + item.count + ' 次 · ' + (item.model ?? '未知模型')
            + ' · ' + date(item.last_at_ms) + ' · 示例请求 ' + item.sample_request_id, 'warn')
        }
      }
    }
  })
}

function poolBalance(tr, p) {
  const unlimited = p.metering_mode === 'unlimited'
  const share = p.is_owner ? '车主 · 不限' : unlimited ? '不限额' : pct(p.share_percent)
  const title = row(el(tr, 'td'))
  pill(title, p.provider_id, 'info')
  el(title, 'strong', p.pool_name)
  el(title, 'span', share, 'num')
  const amount = el(tr, 'td', null, 'amount')
  const used = '已用 ' + usd(p.consumed_usd)
  if (unlimited) {
    el(amount, 'div', '不限额 · 近 7 天' + used, 'num')
    return
  }
  const percent = p.remaining_percent
  if (p.metering_mode === 'quota_percent') {
    const headline = p.is_owner
      ? '池余量 ' + usd(p.pool_remaining_usd ?? p.remaining_usd) + ' / 整周估值 ' + usd(p.capacity_usd)
      : '可用 ' + usd(p.remaining_usd) + ' / 周上限 ' + usd(p.allocated_usd)
    bar(amount, percent, headline + ' · ' + pct(percent), percent <= 0 ? 'over' : percent <= 20 ? 'warn' : '')
    if (!p.is_owner) {
      el(amount, 'small', '整周估值 ' + usd(p.capacity_usd) + ' × ' + pct(p.share_percent)
        + (p.pool_remaining_usd == null ? '' : ' · 池余量 ' + usd(p.pool_remaining_usd)))
    }
    el(amount, 'small', (p.is_owner ? '本人' : '') + '请求计价 ' + (p.priced_usd == null ? '待同步' : usd(p.priced_usd))
      + ' · 额度折算已用 ' + usd(p.consumed_usd))
    const details = []
    if (p.pending_usd > 0) details.push('已用含待对账 ' + usd(p.pending_usd))
    if (p.held_usd > 0) details.push('临时预留 ' + usd(p.held_usd))
    if (details.length) el(amount, 'small', details.join(' · '))
    return
  }
  const label = (p.is_owner ? '池余量 ' : '剩 ') + pct(percent) + ' · ' + usd(p.remaining_usd)
    + (p.is_owner ? '' : ' / ' + usd(p.allocated_usd)) + '（' + used + '）'
  bar(amount, percent, label, percent <= 0 ? 'over' : percent <= 20 ? 'warn' : '')
}

function membersView() {
  const {alerts, member_balances, unmanaged_keys, pool_stats, unbound_groups} = data.overview
  const unbound = new Map(unbound_groups.map(g => [g.group_id, g.account_names.join(' / ') + '（待纳管）']))
  function reveal(target) {
    search.value = state.memberSearch = ''
    draw()
    $(target)?.scrollIntoView({block: 'nearest'})
  }
  if (Object.values(alerts).some(n => n > 0)) {
    const strip = el(panel, 'div', null, 'row alerts')
    for (const [count, label, action] of [
      [alerts.billing_pending_count, '未计价', pendingDialog],
      [alerts.unmanaged_key_count, '待配置', () => reveal('.unmanaged')],
      [alerts.unbound_group_count, '待纳管分组', () => switchTab(1)]
    ]) if (count > 0) btn(strip, label + ' · ' + count, action, 'quiet warn')
    if (alerts.deleted_member_count > 0) {
      btn(strip, '已删除 · ' + alerts.deleted_member_count, deletedMembersDialog, 'quiet')
    }
  }
  const search = el(panel, 'input')
  search.type = 'search'
  search.placeholder = '搜索成员或池名'
  search.value = state.memberSearch
  const body = grid(panel, ['成员','所属拼车池与份额','各池当前余量','Fast 与加速线路','状态'])
  body.parentElement.className = 'members'
  function draw() {
    body.replaceChildren()
    const query = state.memberSearch.trim().toLowerCase()
    const matches = name => name?.toLowerCase().includes(query)
    for (const key of unmanaged_keys) {
      const names = key.groups.map(id => pool_stats[id]?.display_name ?? unbound.get(id))
      if (!matches(key.name) && !names.some(matches)) continue
      const pool_allocations = key.groups.filter(id => pool_stats[id]).map(pool_id => ({pool_id, share_percent: 0}))
      const [tr] = expandable(key.id, {display_name: key.name, pool_allocations}, 1)
      tr.classList.add('unmanaged')
      pill(tr.firstElementChild, '待配置', 'warn')
      el(tr, 'td', names.join(' / ') || '未绑定分组')
      el(tr, 'td', '—')
      el(tr, 'td', '—')
      pill(el(tr, 'td'), key.enabled ? 'CPR 已启用' : 'CPR 已停用', key.enabled ? 'good' : '')
    }
    for (const [id,m] of currentMembers()) {
      const host = member_balances[id]
      if (![m.display_name, host.host_name, ...host.pools.map(p => p.pool_name)].some(matches)) continue
      const count = host.pools.length || 1
      const rows = expandable(id, m, count)
      const tr = rows[0]
      if (host.host_name && host.host_name !== m.display_name) {
        el(tr.firstElementChild, 'small', 'CPR 现名：' + host.host_name)
      }
      if (!host.pools.length) {
        el(tr, 'td', '未分配拼车池')
        el(tr, 'td', '—')
      }
      for (const [i,p] of host.pools.entries()) {
        poolBalance(rows[i], p)
      }
      const access = el(tr, 'td')
      access.rowSpan = count
      const f = m.fast_policy
      const timed = f.mode === 'timed'
      const active = f.allowed && (f.mode === 'enabled' || timed && f.until_ms > Date.now())
      const mode = timed ? (active ? left(f.until_ms) : '跟随客户端') : fastModes[f.mode]
      el(access, 'div', 'Fast · ' + mode, active ? 'info' : '')
      for (const [line, grant] of entries(m.line_grants)) {
        if (grant.enabled && data.lines.lines[line]) grantButton(access, id, line, true)
      }
      const status = el(tr, 'td')
      status.rowSpan = count
      pill(status, m.enabled ? '启用' : '禁用', m.enabled ? 'good' : '')
      if (!host.host_enabled) pill(status, 'CPR 已停用')
      if (host.unpriced_count > 0) btn(status, '未计价 · ' + host.unpriced_count, pendingDialog, 'pill warn')
    }
    if (!body.children.length) el(el(body, 'tr'), 'td', '暂无匹配成员').colSpan = 5
  }
  function expandable(id, m, count) {
    const open = state.expanded === id
    const toggle = () => { state.expanded = open ? null : id; draw() }
    const rows = Array.from({length: count}, () => {
      const tr = el(body, 'tr', null, open ? 'member open' : 'member')
      tr.onclick = toggle
      return tr
    })
    const name = el(rows[0], 'td')
    name.rowSpan = count
    btn(name, (open ? '▾ ' : '▸ ') + m.display_name, toggle, 'name').setAttribute('aria-expanded', open)
    if (open) {
      const cell = el(el(body, 'tr'), 'td', null, 'expanded')
      cell.colSpan = 5
      memberFields(el(cell, 'form'), id, m, toggle)
    }
    return rows
  }
  search.oninput = () => { state.memberSearch = search.value; draw() }
  draw()
}
