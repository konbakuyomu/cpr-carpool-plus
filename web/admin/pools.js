const modes = {quota_percent:'周额度百分比', usd_rolling_7d:'滚动 7 天 USD', unlimited:'不限额'}
const types = {exclusive:'独享', single_carpool:'单号拼车', weighted_multi:'多号加权'}

function poolEditor(id, selectedGroup) {
  const p = data.pools[id] ?? {}
  modal(id ? '编辑拼车池' : '新建拼车池', form => {
    const groups = data.overview.unbound_groups
    const group = id ? null : field(form, 'CPR 分组', selectedGroup,
      groups.map(g => [g.group_id, g.provider_id + ' · ' + g.account_names.join(' / ')]))
    const name = field(form, '池名', p.display_name)
    name.placeholder = '留空自动使用账号名'
    const options = row(form)
    const meter = field(options, '计量模式', p.metering_mode, entries(modes))
    const type = field(options, '池类型', p.pool_topology, entries(types))
    const prior = field(form, '每账号先验 USD（0 使用套餐先验）', p.default_account_prior_usd ?? 0, 'number')
    prior.required = true
    const lend = field(form, '允许借给备用池', p.allow_backup_lend, 'checkbox')
    const hint = field(advanced(form), '选择偏好', p.selection_hint)
    return () => {
      const provider = id ? p.provider_id : groups[group.selectedIndex].provider_id
      return save('pools', id ?? group.value, {
        ...p, provider_id: provider, display_name: name.value.trim(), account_epochs: p.account_epochs ?? {},
        metering_mode: meter.value, pool_topology: type.value, allow_backup_lend: lend.checked,
        default_account_prior_usd: prior.valueAsNumber, selection_hint: hint.value.trim() || null
      })
    }
  })
}

function poolsView() {
  const top = row(panel)
  const available = data.overview.unbound_groups.length
  btn(top, '+ 新建拼车池', () => poolEditor(), 'primary').disabled = !available
  el(top, 'small', available ? available + ' 个分组待纳管' : '暂无未纳管分组')
  if (available) {
    const pending = el(panel, 'article')
    el(pending, 'h2', '待纳管分组')
    for (const group of data.overview.unbound_groups) {
      const line = row(pending)
      pill(line, group.provider_id, 'info')
      el(line, 'span', group.account_names.join(' / '), 'grow')
      btn(line, '启用为拼车池', () => poolEditor(null, group.group_id), 'primary')
    }
  }
  for (const [id,p] of entries(data.overview.pool_stats)) {
    const card = el(panel, 'article')
    const header = el(card, 'header')
    const title = row(header)
    el(title, 'h2', p.display_name)
    pill(title, p.provider_id, 'info')
    pill(title, types[p.pool_topology])
    pill(title, modes[p.metering_mode])
    if (p.allow_backup_lend) pill(title, '可外借', 'good')
    btn(header, '编辑', () => poolEditor(id))
    for (const a of p.accounts) {
      const line = row(card)
      el(line, 'strong', a.name || '未命名账号', 'grow')
      if (!a.enabled) pill(line, a.enabled == null ? '账号未找到' : '禁用')
      if (a.used_percent == null) el(line, 'small', '官方周额度暂无观测', 'grow')
      else {
        const meter = el(line, 'div', null, 'grow')
        bar(meter, a.used_percent, '官方周额度已用 ' + pct(a.used_percent), a.limit_reached)
        if (a.reset_at_ms > Date.now()) el(meter, 'small', left(a.reset_at_ms) + '后重置')
        meter.title = '观测于 ' + date(a.observed_at_ms)
      }
      el(line, 'small', '站外 ' + pct(a.unattributed_external) + ' · 参考容量 ' + usd(a.capacity_usd))
      btn(line, '换号重置周期', () => modal('确认重置周期', form => {
        el(form, 'p', '确认已更换「' + a.name + '」的账号并开始新周期？')
        return () => {
          const pool = data.pools[id]
          const next = /^\d+$/.test(a.epoch) ? String(BigInt(a.epoch) + 1n) : a.epoch + '-1'
          return save('pools', id, {...pool, account_epochs: {...pool.account_epochs, [a.account_id]: next}})
        }
      }, '确认重置'), 'error')
    }
    const summary = row(card)
    el(summary, 'h3', '池内成员 · ' + p.member_count)
    const total = p.allocated_share_percent
    const tip = total > 100 ? ' · 超额分配' : total < 100 ? ' · 未分满' : ''
    pill(summary, '总份额 ' + pct(total) + tip, total > 100 ? 'error' : total < 100 ? 'warn' : 'good')
    for (const [key,m] of entries(data.members)) {
      if (!data.overview.member_balances[key].host_exists) continue
      const policy = m.provider_policies[p.provider_id]
      if (policy?.primary_pool_id !== id) continue
      const update = patch => save('members', key, {...m, provider_policies: {
        ...m.provider_policies, [p.provider_id]: {...policy, ...patch}
      }})
      const line = row(card)
      el(line, 'span', m.display_name, 'grow')
      if (!m.enabled) pill(line, '已停用（不计份额）')
      if (policy.is_owner) pill(line, '车主', 'info')
      if (policy.temporary_relax_until_ms > Date.now()) pill(line, '不限至 ' + date(policy.temporary_relax_until_ms), 'warn')
      const share = field(line, '份额 %', policy.share_percent, 'number')
      share.max = '100'
      share.required = true
      btn(line, '保存份额', async () => {
        if (!share.reportValidity()) return
        await update({share_percent: share.valueAsNumber})
        await load()
      })
      btn(line, '临时不限份额', () => modal(m.display_name + ' · ' + p.display_name, form => {
        const end = relaxFields(form, policy, () => id)
        return () => update({temporary_relax_until_ms: timestamp(end)})
      }))
    }
  }
}
