function capabilityLabel(p) {
  return ({verified:'编程已验证', baseline:'保持原有 GPT', partial:'部分可用'})[p.status] || '待验证'
}

function capabilityEditor(p) {
  modal(p.model + ' · ' + p.lineName, form => {
    const source = p.declared
    const rule = p.override
    const isGrok = p.provider === 'xai'
    const show = v => v == null ? '未声明' : Array.isArray(v) ? v.join(' / ')
      : typeof v === 'boolean' ? (v ? '开' : '关') : v.toLocaleString('en-US')
    el(form, 'small', [p.provider, p.access, p.protocol, capabilityLabel(p)].join(' · '))
    const table = grid(form, ['字段','CPR 上游目录','生效值','来源'])
    table.closest('table').classList.add('capability-table')
    const labels = [
      ['标准窗口','contextWindow'], ['最大窗口','maxContextWindow'], ['有效占比 %','effectivePercent'],
      ['有效窗口','effectiveWindow'], ['压缩阈值','compact'], ['输入类型','inputModalities'],
      ['可选推理档','reasoningLevels'], ['默认推理档','defaultReasoningLevel','effort'],
      ['普通函数','functions'], ['自由格式补丁','patch'], ['分组工具','namespace'], ['工具搜索','search'], ['并行声明','supportsParallelToolCalls']
    ]
    for (const [title, k, setting = k] of labels) {
      const tr = el(table, 'tr')
      const origin = rule[setting] != null && !p.stale ? '线路覆盖'
        : k === 'functions' || k === 'namespace' ? (p.tested ? '编程实测' : '未验证')
        : k === 'effectiveWindow' || k === 'compact' && source[k] == null ? '按窗口计算' : '自动同步'
      for (const v of [title,show(source[k]),show(p.effective[k]),origin]) el(tr,'td',v)
    }
    el(form, 'small', '最近采集 ' + date(p.observed) + ' · 目录变更时同步，未变更时每日更新采集时间。')
    if (p.tested) {
      el(form, 'p', p.testedAt + ' · 合成请求通过普通函数、补丁、同名分组、搜索、多轮和并行调用。并行声明与客户端实发值分开记录。')
    }
    if (p.notices.length) el(form, 'p', p.notices.join(' '), 'warn')
    if (!isGrok) return
    el(form, 'h3', '此线路的覆盖值')
    el(form, 'small', '留空表示自动同步。只允许缩小窗口或关闭工具。调整后请新建会话，旧静态卡片需重新导入。')
    const controls = el(form, 'div', null, 'capability-controls')
    const fields = {}
    for (const [title, k] of [['标准窗口','contextWindow'], ['最大窗口','maxContextWindow'], ['压缩阈值','compact']]) {
      const input = field(controls, title, rule[k], 'number')
      input.min = 1
      input.step = 1
      if (source[k] && k !== 'compact') input.max = source[k]
      input.placeholder = '自动'
      fields[k] = input
    }
    const effort = field(controls, '默认推理档', rule.effort || 'auto', [['auto','自动'], ...(source.reasoningLevels || []).map(l => [l,l])])
    const toggle = (label, key) => field(controls, label, rule[key] === false ? 'off' : 'auto', [['auto','自动'],['off','关闭']])
    const patch = toggle('专用补丁', 'patch')
    const search = toggle('工具搜索', 'search')
    btn(row(form), '全部恢复自动', () => {
      for (const input of Object.values(fields)) input.value = ''
      effort.value = patch.value = search.value = 'auto'
    })
    return () => {
      const policy = {}
      for (const [key,input] of entries(fields)) if (input.value) policy[key] = Number(input.value)
      if (effort.value !== 'auto') policy.effort = effort.value
      if (patch.value === 'off') policy.patch = false
      if (search.value === 'off') policy.search = false
      return api('capabilities', {id:p.id, version:data.capabilities.version, value:{line:p.line, policy}})
    }
  }, '保存线路设置')
}

function capabilitiesView() {
  const profiles = data.capabilities.profiles
  const head = row(panel)
  el(head, 'h2', 'Codex 模型能力', 'grow')
  if (!profiles.length) {
    el(panel, 'p', '尚无目录记录。成员查询远程目录或在自助页选择 Codex 模型后，刷新这里查看。')
    return
  }
  const routes = new Map(profiles.map(p => [p.line, p.lineName]))
  const current = routes.has(state.modelLine) ? state.modelLine : ''
  const choose = field(head, '查看线路', current || '@main', Array.from(routes, ([key, name]) => [key || '@main', name]))
  choose.onchange = () => { state.modelLine = choose.value === '@main' ? '' : choose.value; render() }
  el(panel, 'small', '显示已采集的上游声明。线路只覆盖目录设置，授权和计费仍由成员、Key 与账号池决定。')
  const tbody = grid(panel, ['模型 / 接入','标准 / 最大窗口','默认推理','来源','编程能力',''])
  const num = n => n == null ? '未声明' : n.toLocaleString('en-US')
  for (const p of profiles.filter(p => p.line === current)) {
    const tr = el(tbody, 'tr')
    const cell = el(tr,'td')
    el(cell, 'strong', p.model)
    el(cell, 'small', p.provider + ' · ' + p.access)
    el(tr,'td',num(p.effective.contextWindow) + ' / ' + num(p.effective.maxContextWindow),'num')
    el(tr,'td',p.effective.defaultReasoningLevel || '未声明')
    el(tr,'td',p.stale ? '覆盖已失效' : Object.keys(p.override).length ? '线路覆盖' : '自动同步')
    pill(el(tr,'td'),capabilityLabel(p),p.status === 'verified' ? 'good' : p.autoImport ? '' : 'warn')
    btn(el(tr,'td'),p.provider === 'xai' ? '查看与调整' : '查看', () => capabilityEditor(p))
  }
}
