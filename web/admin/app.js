const tabs = ['成员与额度', '拼车池', '线路管理', '对账与设置']
const views = [membersView, poolsView, linesView, settingsView]

function theme() {
  document.documentElement.dataset.theme = bridge.theme
}
function render() {
  panel.replaceChildren()
  if (data.overview) views[state.tab]()
}
function switchTab(index, target) {
  state.tab = index
  Array.from($('nav').children).forEach((b, i) => b.setAttribute('aria-selected', String(index === i)))
  render()
  if (target) $(target)?.scrollIntoView({block: 'start'})
}
async function load() {
  const status = $('#status')
  status.className = 'busy'
  status.textContent = '同步中…'
  $('#sync').disabled = true
  try {
    const routes = ['overview', 'pools', 'members', 'lines', 'billing', 'audit', 'accounts']
    data = Object.fromEntries(await Promise.all(routes.map(async name => [name, await api(name)])))
    render()
    status.className = ''
    status.textContent = '已同步 ' + new Date().toLocaleTimeString()
  } catch (err) { showError(panel, err) }
  finally { $('#sync').disabled = false }
}

theme()
window.addEventListener('codex-proxy-themechange', theme)
tabs.forEach((name, i) => btn($('nav'), name, () => switchTab(i)))
$('#sync').onclick = load
switchTab(0)
load()
