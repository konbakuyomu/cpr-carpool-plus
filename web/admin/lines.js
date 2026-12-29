function grantFields(parent, title, grant) {
  const line = row(parent)
  const enabled = field(line, title, grant?.enabled, 'checkbox')
  const end = field(line, '到期', local(grant?.expires_at_ms), 'datetime-local')
  end.onchange = () => { enabled.checked = true }
  for (const days of [7,30]) btn(line, '+' + days + '天', () => {
    end.value = local(Math.max(Date.now(), timestamp(end)) + days * day)
    enabled.checked = true
  })
  btn(line, '长期有效', () => { end.value = ''; enabled.checked = true })
  btn(line, '停用', () => { enabled.checked = false })
  return () => ({enabled: enabled.checked, expires_at_ms: timestamp(end)})
}

function grantButton(parent, id, key, withName) {
  const m = data.members[id]
  const name = data.lines.lines[key].display_name
  const grant = m.line_grants[key]
  const end = grant?.expires_at_ms
  const status = !grant?.enabled ? '未开通' : end == null ? '长期有效' :
    end <= Date.now() ? '已到期' : '剩 ' + Math.ceil((end - Date.now()) / day) + ' 天'
  const tone = !grant?.enabled ? '' : end == null ? 'good' : 'warn'
  const button = btn(parent, (withName ? name + ' · ' : '') + status, () => {
    modal(m.display_name + ' · ' + name, form => {
      const read = grantFields(form, '启用', grant)
      return () => save('members', id, {...m, line_grants: {...m.line_grants, [key]: read()}})
    })
  }, 'pill ' + tone)
  if (end != null) button.title = date(end)
}

function saveLine(id, line) {
  return save('lines', 'registry', {...data.lines, lines: {...data.lines.lines, [id]: line}})
}

function lineEditor(id) {
  const line = data.lines.lines[id] ?? {}
  modal(id ? '编辑线路' : '新增线路', form => {
    const name = field(form, '线路名称', line.display_name)
    name.required = true
    const key = id ? null : field(form, '线路代号（与入口配置一致）', '')
    if (key) key.required = true
    const flags = row(form)
    const enabled = field(flags, '启用', line.enabled ?? true, 'checkbox')
    const maintenance = field(flags, '维护中', line.maintenance, 'checkbox')
    const url = field(form, '公网地址', line.public_base_url, 'url')
    const note = field(form, '备注', line.note)
    return () => {
      const code = id ?? key.value.trim()
      if (!id && Object.hasOwn(data.lines.lines, code)) throw Error('线路代号已使用')
      return saveLine(code, {id: code, display_name: name.value.trim(), enabled: enabled.checked,
        maintenance: maintenance.checked, public_base_url: url.value.trim() || null, note: note.value.trim() || null})
    }
  })
}

function linesView() {
  const card = el(panel, 'article')
  el(card, 'h2', '公共接口地址')
  const top = row(card)
  const url = field(top, '免费主站', data.lines.free_base_url, 'url')
  url.parentElement.className = 'grow'
  btn(top, '保存地址', async () => {
    if (!url.reportValidity()) return
    await save('lines', 'registry', {...data.lines, free_base_url: url.value.trim() || null})
    await load()
  }, 'primary')
  const list = el(panel, 'article')
  const header = el(list, 'header')
  el(header, 'h2', '加速线路')
  btn(header, '+ 新增线路', () => lineEditor(), 'primary')
  const lines = entries(data.lines.lines)
  for (const [id,line] of lines) {
    const item = row(list)
    el(item, 'strong', line.display_name)
    pill(item, line.enabled ? '启用' : '禁用', line.enabled ? 'good' : '')
    if (line.maintenance) pill(item, '维护中', 'warn')
    el(item, 'small', line.public_base_url || '未配置公网地址', 'grow')
    btn(item, line.maintenance ? '结束维护' : '开启维护', async () => {
      await saveLine(id, {...line, maintenance: !line.maintenance})
      await load()
    })
    btn(item, '编辑', () => lineEditor(id))
  }
  el(panel, 'h2', '成员 × 全线路')
  const body = grid(panel, ['成员', ...lines.map(([,line]) => line.display_name)])
  for (const [id,m] of entries(data.members)) {
    if (data.overview.member_balances[id].host_exists === false) continue
    const tr = el(body, 'tr')
    el(tr, 'td', m.display_name)
    for (const [key] of lines) {
      const cell = el(tr, 'td')
      grantButton(cell, id, key, false)
      cell.onclick = () => cell.firstElementChild.click()
    }
  }
}
