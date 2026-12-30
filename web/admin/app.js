const tabs = ['成员与余量', '拼车池', '加速线路', '模型能力']
const views = [membersView, poolsView, linesView, capabilitiesView]

function theme() {
  document.documentElement.dataset.theme = bridge.theme
}
function render() {
  panel.replaceChildren()
  if (data.overview) views[state.tab]()
}
function switchTab(index) {
  state.tab = index
  Array.from($('nav').children).forEach((b, i) => b.setAttribute('aria-selected', String(index === i)))
  render()
}
async function load() {
  const status = $('#status')
  status.className = 'busy'
  status.textContent = '同步中…'
  $('#sync').disabled = true
  try {
    const routes = ['overview', 'pools', 'members', 'lines', 'audit', 'accounts', 'capabilities']
    data = Object.fromEntries(await Promise.all(routes.map(async name => [name, await api(name)])))
    render()
    $('#audit').disabled = false
    status.className = ''
    status.textContent = '已同步 ' + new Date().toLocaleTimeString()
  } catch (err) { showError(panel, err) }
  finally { $('#sync').disabled = false }
}

theme()
window.addEventListener('codex-proxy-themechange', theme)
tabs.forEach((name, i) => btn($('nav'), name, () => switchTab(i)))
$('#audit').onclick = () => modal('操作记录 · 今日 UTC', form => {
  const log = grid(form, ['时间','动作','对象','版本号'])
  for (const entry of data.audit.entries.slice().reverse()) {
    const tr = el(log, 'tr')
    el(tr, 'td', date(entry.at), 'num')
    el(tr, 'td', entry.action)
    el(tr, 'td', entry.target_name)
    el(tr, 'td', entry.version, 'num')
  }
  if (!log.children.length) el(el(log, 'tr'), 'td', '今日暂无操作记录').colSpan = 4
})
$('#sync').onclick = load
switchTab(0)
load()
