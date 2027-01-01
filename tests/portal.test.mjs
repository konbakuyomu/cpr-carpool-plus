import test from 'node:test'
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import vm from 'node:vm'

const script = readFileSync(new URL('../web/portal/app.js', import.meta.url), 'utf8')
const key = 'demo-key+/='
const receipt = {
  display_name: 'test', fast_policy: {}, providers: { openai: [{}], xai: [{}] },
  free_base_url: 'https://main.example/v1/',
  lines: { edge: { name: '加速线', public_base_url: 'https://edge.example', expires_at_ms: Date.now() + 60000 } }
}

function testDocument() {
  const nodes = new Map()
  function element(tag) {
    const children = []
    const node = {
      tag, dataset: {}, style: { setProperty(){} },
      children, get firstElementChild(){ return children[0] }, get parentElement(){ return this.parent },
      setAttribute(key, value){ this[key] = String(value) }, showModal(){ this.open = true },
      classList: { add(){}, remove(){}, toggle(){}, contains(){ return false } },
      append: child => {children.push(child);child.parent=node}, prepend: child => {children.unshift(child); child.parent=node},
      replaceChildren(){ children.length = 0 }, focus(){}, scrollIntoView(){}, remove(){ this.parent?.detach(this) },
      detach(child){ const i=children.indexOf(child);if(i>=0)children.splice(i,1) },
      all(){ return [this, ...children.flatMap(c => c.all())] },
      querySelector(tag){ return this.all().find(c => tag.startsWith('.') ? c.className?.split(' ').includes(tag.slice(1)) : c.tag === tag) }
    }
    return node
  }
  const get = id => {
    if (!nodes.has(id)) nodes.set(id, element(id))
    return nodes.get(id)
  }
  return { get, element }
}

// Run the page entry point and capture only what a user can launch or copy.
async function openPage(models, options = {}) {
  const { get, element } = testDocument()
  const page = get('receipt')
  const window = { location: {}, addEventListener(){} }
  let copied
  const requests = []
  let loggedIn = false
  const fetch = async (path, init) => {
    requests.push([path, init])
    if (path === '/carpool-usage/api/login') {
      loggedIn = true
      return new Response(null, { status: 204 })
    }
    if (path === '/carpool-usage/api/me') {
      if (!loggedIn && !options.resume) return new Response(null, { status: 401 })
      return Response.json(loggedIn && options.changed ? options.changed : receipt)
    }
    if (path.endsWith('/codex-models') || path.endsWith('/grok-route')) {
      const id=init.headers['X-Carpool-Line']
      const active=options.changed ?? receipt
      const public_base_url=options.route ? options.route() : id ? active.lines[id]?.public_base_url : active.free_base_url
      if (path.endsWith('/grok-route')) return Response.json({public_base_url}, {status:options.status ?? 200})
      if (options.wait) await options.wait
      const current = options.lookup ? options.lookup() : models
      const capabilities = Object.fromEntries(current.map(m => [m.model,options.info?.[m.model] ??
        {provider:'openai',status:'baseline',autoImport:true,effective:m}]))
      return Response.json({ models:current, capabilities, public_base_url }, { status: options.status ?? 200 })
    }
    throw Error('unexpected request')
  }
  vm.runInNewContext(script, {
    window, navigator: { userAgent: 'test', userActivation: { isActive: !options.slow },
      clipboard: { writeText(v){ copied = v } } },
    document: { getElementById: get, createElement: element, addEventListener(){},
      dispatchEvent(){}, querySelectorAll(){ return [] } },
    fetch, CustomEvent: class {}, setTimeout(){}, clearTimeout(){}, setInterval(){}, clearInterval(){},
    TextEncoder, btoa, URLSearchParams, AbortSignal, requestAnimationFrame(fn){ fn() }
  })
  const submit = form => {
    form.querySelector('input').value = key
    return form.onsubmit({ preventDefault(){}, target: form })
  }
  await new Promise(resolve => setImmediate(resolve))
  if (!options.resume) {
    get('login').append(element('input'))
    await submit(get('login'))
  }
  return {
    async click(label, index = 0) {
      const b = page.all().filter(c => c.tag === 'button' && c.textContent === label)[index]
      assert.ok(b, label)
      await b.onclick()
    },
    rekey: () => submit(page.querySelector('form')),
    refresh: () => get('refresh').onclick(),
    controls: tag => page.all().filter(c=>c.tag===tag),
    requests, window, copied: () => copied, status: () => get('status').textContent,
    labels: () => page.all().map(n => n.textContent).filter(Boolean).join(' '),
    link() {
      const url = new URL(window.location.href)
      assert.equal(url.protocol, 'ccswitch:')
      const q = url.searchParams
      return { q, config: Buffer.from(q.get('config'), 'base64').toString('utf8') }
    }
  }
}

test('receipt distinguishes upstream quota, member budget and temporary holds', async () => {
  const pool = { pool_name: 'Pro', metering_mode: 'quota_percent', remaining_percent: 85.471,
    remaining_usd: 1509.419, allocated_usd: 1766, held_usd: 4.415,
    weekly_used_percent: [11], ledger_stale: false, capacity_usd: 3532,
    consumed_usd: 252.166, priced_usd: 251.28, pending_usd: 3.45 }
  const open = p => openPage([], { changed:{ ...receipt, providers:{ openai:[p] } } })
  const fresh = await open(pool)
  assert.match(fresh.labels(), /官方周额度.*已用 11%.*剩余 89%/)
  assert.match(fresh.labels(), /我的可用预算.*85\.5%.*\$1509\.42/)
  assert.match(fresh.labels(), /我的临时预留.*\$4\.42/)
  assert.match(fresh.labels(), /我的周上限.*\$1766\.00/)
  assert.match(fresh.labels(), /本周请求计价.*\$251\.28/)
  assert.match(fresh.labels(), /额度折算已用.*\$252\.17/)
  assert.match(fresh.labels(), /其中待对账.*\$3\.45/)
  assert.doesNotMatch(fresh.labels(), /对账延迟/)
  const stale = await open({ ...pool, weekly_used_percent:[0, null, 100], ledger_stale:true })
  assert.match(stale.labels(), /已用 0%.*暂无数据.*已用 100%/)
  assert.match(stale.labels(), /对账延迟/)
  assert.doesNotMatch(stale.status(), /已同步/)
  const unlimited = await open({ pool_name:'Other', metering_mode:'unlimited', remaining_usd:null })
  assert.match(unlimited.labels(), /不限/)
  assert.doesNotMatch(unlimited.labels(), /官方周额度|临时预留|undefined|NaN/)
})

test('admin separates a deleted key from its namesake even during search', async () => {
  const { get, element } = testDocument()
  const policy = { display_name:'Same', enabled:true, fast_policy:{mode:'disabled'}, line_grants:{} }
  const pool = { pool_name:'Old pool', provider_id:'p', metering_mode:'unlimited', consumed_usd:9,
    recent_usage:{ count:3, priced_usd:9, last_at_ms:1234,
      unpriced:[{ model:'old-model', count:1, last_at_ms:1234, sample_request_id:'old-request' }] } }
  const live = { host_exists:true, host_enabled:true, pools:[] }
  const fixture = {
    members:{ old:policy, current:policy, paused:{ ...policy, display_name:'Paused', enabled:false } },
    overview:{ alerts:{deleted_member_count:1, billing_pending_count:0}, unmanaged_keys:[],
      unbound_groups:[], unpriced_alerts:[], member_balances:{
        old:{ display_name:'Same', host_exists:false, unpriced_count:1, pools:[pool] },
        current:live, paused:{ ...live, host_enabled:false }
      } }
  }
  const ctx = vm.createContext({ window:{}, document:{querySelector:get, createElement:element}, fixture })
  for (const file of ['core','members']) {
    vm.runInContext(readFileSync(new URL('../web/admin/' + file + '.js', import.meta.url),'utf8'),ctx)
  }
  vm.runInContext('data = fixture; membersView()',ctx)
  const panel = get('#panel')
  const labels = node => node.all().map(n => n.textContent).filter(Boolean).join(' ')
  assert.equal(panel.all().filter(n => n.textContent === '▸ Same').length, 1)
  assert.match(labels(panel), /Paused.*禁用.*CPR 已停用/)
  assert.doesNotMatch(labels(panel), /Old pool|未计价|已在 CPR 删除/)
  const search = panel.querySelector('input')
  search.value = 'Old pool'
  search.oninput()
  assert.match(labels(panel), /暂无匹配成员/)
  await panel.all().find(n => n.textContent === '已删除 · 1').onclick({stopPropagation(){}})
  const dialog = get('dialog form')
  assert.equal(get('dialog').open, true)
  assert.match(labels(dialog), /Same.*Old pool.*\$9\.00.*old-model.*old-request/)
  assert.doesNotMatch(labels(dialog), /保存|移除|当前余量|Fast|授权|Paused|undefined|NaN/)
  assert.equal(search.value, 'Old pool')
  // A policy added between the overview and members requests has no host facts yet.
  fixture.members.later = { ...policy, display_name:'Later' }
  delete fixture.overview.member_balances.old
  fixture.overview.alerts.deleted_member_count = 0
  panel.replaceChildren()
  vm.runInContext("state.memberSearch = ''; membersView()",ctx)
  assert.equal(panel.all().filter(n => n.textContent === '▸ Same').length, 1)
  assert.doesNotMatch(labels(panel), /已删除|Later/)
})

test('admin distinguishes pool capacity, shared remainder and member budget', () => {
  function render(extra) {
    const labels = []
    const node = () => ({ append(){}, style:{ setProperty(){} }, set textContent(v){ labels.push(v) } })
    const ctx = vm.createContext({ window:{}, document:{ querySelector:node, createElement:node },
      requestAnimationFrame:fn=>fn(), tr:node(), pool:{ metering_mode:'quota_percent',
        pool_name:'Pool', provider_id:'test', capacity_usd:2000, allocated_usd:500,
        share_percent:25, remaining_usd:480, remaining_percent:96, consumed_usd:20,
        priced_usd:19.5, pool_remaining_usd:1200, ...extra } })
    for (const file of ['core','members']) {
      vm.runInContext(readFileSync(new URL('../web/admin/' + file + '.js', import.meta.url),'utf8'),ctx)
    }
    vm.runInContext('poolBalance(tr, pool)',ctx)
    return labels.join(' ')
  }
  assert.match(render({}), /可用.*\$480\.00.*周上限.*\$500\.00/)
  const owner = render({ is_owner:true, remaining_usd:1200, remaining_percent:60, allocated_usd:2000 })
  assert.match(owner, /池余量.*\$1200\.00.*整周估值.*\$2000\.00/)
  assert.match(owner, /请求计价.*\$19\.50.*额度折算已用.*\$20\.00/)
  assert.doesNotMatch(render({ metering_mode:'unlimited' }), /整周估值|周上限/)
})

test('Codex import includes the member catalog and preserves the selected route and key', async () => {
  const other = { model:'gpt-test', displayName:'测试', reasoningLevels:['medium','high'] }
  const preferred = { model:'gpt-6.2-sol', contextWindow:500000 }
  const page = await openPage([other, preferred])
  for (const [index, host] of ['main','edge'].entries()) {
    await page.click('导入 CC Switch (Codex)', index)
    await page.click('确认导入 CC Switch')
    const { q, config } = page.link()
    assert.equal(q.get('configFormat'), 'json')
    assert.equal(q.get('app'), 'codex')
    assert.equal(q.get('apiFormat'), 'openai_responses')
    assert.equal(q.get('model'), preferred.model)
    assert.equal(q.get('enabled'), 'true')
    assert.equal(q.get('apiKey'), key)
    const base = 'https://' + host + '.example/v1'
    assert.equal(q.get('endpoint'), base)
    const payload = JSON.parse(config)
    assert.deepEqual(payload.modelCatalog.models, [preferred, other])
    assert.ok(payload.config.includes('model_catalog_url = "' + base + '/models?carpool_models=gpt-6.2-sol,gpt-test"'))
    assert.ok(payload.config.includes('experimental_bearer_token = "' + key + '"'))
    assert.match(payload.config, /supports_websockets = true/)
    assert.match(payload.config, /remote_compaction = "v2"/)
  }
  const lookup = page.requests.find(([url]) => url === '/carpool-usage/api/codex-models')
  assert.equal(lookup[1].headers.Authorization, 'Bearer ' + key)
  assert.equal(lookup[1].redirect, 'error')
})

test('a restricted key never gains the preferred model or an unsupported effort', async () => {
  const only = { model:'gpt-test', reasoningLevels:['low','medium'], defaultReasoningLevel:'medium' }
  const page = await openPage([only])
  await page.click('导入 CC Switch (Codex)')
  await page.click('确认导入 CC Switch')
  const { q, config } = page.link()
  assert.equal(q.get('model'), 'gpt-test')
  const payload = JSON.parse(config)
  assert.deepEqual(payload.modelCatalog.models, [only])
  assert.ok(!config.includes('gpt-6.2-sol'))
  assert.match(payload.config, /review_model = "gpt-test"/)
  assert.match(payload.config, /model_reasoning_effort = "medium"/)
})

test('failed, empty or oversized catalogs do not launch a broken import', async () => {
  for (const [models, status] of [[[],200],[[],503],[[],403],[[{model:'m',displayName:'x'.repeat(24000)}],200]]) {
    const page = await openPage(models, { status })
    await page.click('导入 CC Switch (Codex)')
    if (models.length) await page.click('确认导入 CC Switch')
    assert.equal(page.window.location.href, undefined)
    assert.match(page.status(), /重试|没有可导入|验证|过长/)
  }
})

test('copy uses a scoped catalog, native Grok import works independently', async () => {
  const page = await openPage([{model:'gpt-6.2-sol'}])
  await page.click('复制 Codex 配置')
  await page.click('确认复制配置')
  assert.match(page.copied(), /\[features\]\napi_key_model_discovery = true/)
  assert.match(page.copied(), /model = "gpt-6.2-sol"/)
  assert.match(page.copied(), /carpool_models=gpt-6.2-sol/)
  const count=page.requests.length
  await page.click('导入 CC Switch (Grok)', 1)
  const { q, config } = page.link()
  assert.equal(q.get('configFormat'), 'toml')
  assert.equal(q.get('app'), 'grokbuild')
  assert.equal(q.get('model'), 'grok-4.7')
  assert.match(config, /base_url = "https:\/\/edge.example\/v1"/)
  await page.click('复制 Grok 配置', 1)
  assert.equal(page.copied(), config)
  assert.deepEqual(page.requests.slice(count).map(([path])=>path),Array(2).fill('/carpool-usage/api/grok-route'))
})

test('re-entering a different key cannot reuse a previous member’s line', async () => {
  const page = await openPage([{model:'gpt-test'}], { resume:true, changed:{ ...receipt, lines:{} } })
  await page.click('导入 CC Switch (Codex)', 1)
  await page.rekey()
  assert.match(page.status(), /重新选择/)
  assert.equal(page.window.location.href, undefined)
})

test('a slow lookup waits for a fresh click before opening the external app', async () => {
  const page = await openPage([{ model:'gpt-test' }], { slow:true })
  await page.click('导入 CC Switch (Codex)')
  await page.click('确认导入 CC Switch')
  assert.equal(page.window.location.href, undefined)
  await page.click('立即导入 CC Switch')
  assert.equal(page.link().q.get('model'), 'gpt-test')
})

test('a later Grok click supersedes a pending Codex import', async () => {
  let finish
  const wait = new Promise(resolve => { finish = resolve })
  const page = await openPage([{model:'gpt-test'}], { wait })
  const pending = page.click('导入 CC Switch (Codex)')
  await page.click('导入 CC Switch (Grok)')
  finish()
  await pending
  assert.equal(page.link().q.get('app'), 'grokbuild')
})

test('line URL rotation cancels export, even if the line id and models are unchanged', async () => {
  for (const index of [0,1]) {
    let route=index?receipt.lines.edge.public_base_url:receipt.free_base_url
    const page=await openPage([{model:'gpt-test'}],{route:()=>route})
    await page.click('导入 CC Switch (Codex)',index)
    route='https://new.example'
    await page.click('确认导入 CC Switch')
    assert.equal(page.window.location.href,undefined)
    assert.match(page.status(),/线路地址已变化/)
    await page.click('复制 Grok 配置',index)
    assert.equal(page.copied(),undefined)
  }
})

test('a changed cookie cannot export a different member’s in-memory Grok key',async()=>{
  const options={}
  const page=await openPage([],options)
  options.status=403
  await page.click('复制 Grok 配置')
  assert.equal(page.copied(),undefined)
  assert.match(page.status(),/重新验证/)
  const other={}
  const second=await openPage([],other)
  other.changed={...receipt,display_name:'another'}
  await second.refresh()
  await second.click('复制 Grok 配置')
  assert.equal(second.copied(),undefined)
  assert.match(second.labels(),/重新输入/)
})

test('a delayed user click rechecks revocation before opening the external app',async()=>{
  let count=0
  const page=await openPage([],{slow:true,lookup:()=>[{model:++count<=2?'gpt-test':'changed'}]})
  await page.click('导入 CC Switch (Codex)')
  await page.click('确认导入 CC Switch')
  await page.click('立即导入 CC Switch')
  assert.equal(count,3)
  assert.equal(page.window.location.href,undefined)
  assert.match(page.status(),/权限已变化/)
})

test('a GPT-only selection also scopes the URL of the static card',async()=>{
  const page=await openPage([{model:'gpt-test'},{model:'unknown'}],{info:{unknown:{autoImport:false}}})
  await page.click('导入 CC Switch (Codex)')
  await page.click('确认导入 CC Switch')
  const {config}=page.link()
  assert.match(JSON.parse(config).config,/carpool_models=gpt-test"/)
  assert.ok(!config.includes('unknown'))
})

const fast = { model:'grok-4.7-build-fast', contextWindow:256000, reasoningLevels:['medium','high','xhigh'], defaultReasoningLevel:'medium' }
const verified = { provider:'xai', status:'verified', autoImport:true, effective:{...fast,maxContextWindow:500000,effectiveWindow:243200,compact:230400,patch:true,search:true} }
const partial = { ...verified, status:'partial', autoImport:false, notices:['工具搜索未验证'] }

test('Grok-only member with no verified models must opt in and can choose an effort', async () => {
  const page = await openPage([fast], { changed:{...receipt,providers:{xai:[{}]}},info:{[fast.model]:partial} })
  await page.click('导入 CC Switch (Codex)')
  assert.match(page.labels(), /工具搜索未验证/)
  assert.match(page.labels(), /主动勾选/)
  assert.match(page.labels(), /500,000.*243,200.*230,400/)
  await page.click('确认导入 CC Switch')
  assert.equal(page.window.location.href,undefined)
  const [check] = page.controls('input')
  assert.equal(check.checked,false)
  check.checked = true
  check.onchange()
  const [, level] = page.controls('select')
  assert.equal(level.value,'medium')
  level.value = 'xhigh'
  await page.click('确认导入 CC Switch')
  const {q,config} = page.link()
  assert.equal(q.get('configFormat'),'toml')
  assert.equal(q.get('model'),fast.model)
  assert.match(config,/model_catalog_url = "https:\/\/main.example\/v1\/models\?carpool_models=grok-4\.7-build-fast"/)
  assert.match(config,/model_reasoning_effort = "xhigh"/)
  assert.doesNotMatch(config,/modelCatalog|model_catalog_json|gpt-/)
})

test('the link intersects member choices and the selected line, excluding restricted models', async () => {
  const gpt = {model:'gpt-6.2-sol'}
  const untested = {model:'grok-new'}
  const page = await openPage([fast,untested,gpt],{info:{[fast.model]:verified,[untested.model]:partial}})
  await page.click('导入 CC Switch (Codex)',1)
  const inputs = page.controls('input')
  assert.deepEqual(inputs.map(c=>c.checked),[true,true,false])
  const [model] = page.controls('select')
  model.value=fast.model
  model.onchange()
  await page.click('确认导入 CC Switch')
  const {q,config} = page.link()
  assert.equal(q.get('model'),fast.model)
  assert.match(config,/https:\/\/edge.example\/v1\/models\?carpool_models=grok-4\.7-build-fast,gpt-6.2-sol/)
  assert.ok(!config.includes(untested.model))
  const calls=page.requests.filter(([k])=>k.endsWith('codex-models'))
  assert.equal(calls.length,2)
  assert.ok(calls.every(([,r])=>r.headers['X-Carpool-Line']==='edge'))
})

test('deauthorization between display and confirmation blocks both import and clipboard', async () => {
  for (const copy of [false,true]) {
    let first = true
    const page = await openPage([fast],{info:{[fast.model]:verified},lookup:()=>{
      if(first){first=false;return [fast]}
      return [{model:'gpt-6.2-sol'}]
    }})
    await page.click(copy?'复制 Codex 配置':'导入 CC Switch (Codex)')
    await page.click(copy?'确认复制配置':'确认导入 CC Switch')
    assert.equal(page.window.location.href,undefined)
    assert.equal(page.copied(),undefined)
    assert.match(page.status(),/权限已变化/)
  }
})

test('expired lines are absent and a new selection discards the previous picker', async () => {
  const page=await openPage([fast],{info:{[fast.model]:verified},changed:{...receipt,lines:{edge:{...receipt.lines.edge,expires_at_ms:1}}}})
  await page.click('导入 CC Switch (Codex)')
  assert.equal(page.controls('button').filter(c=>c.textContent==='导入 CC Switch (Codex)').length,1)
  await page.click('复制 Codex 配置')
  assert.equal(page.controls('input').length,1)
  assert.ok(!page.labels().includes('确认导入 CC Switch'))
})

test('offline discovery fallback retains the original static card and requires a separate opt-in',async()=>{
  const page=await openPage([fast],{info:{[fast.model]:verified}})
  await page.click('导入 CC Switch (Codex)')
  const mode=page.controls('select')[2]
  mode.value='static'
  mode.onchange()
  assert.match(page.labels(),/没有专用补丁/)
  const check=page.controls('input')[0]
  assert.equal(check.checked,false)
  check.checked=true
  check.onchange()
  await page.click('确认导入 CC Switch')
  assert.deepEqual(JSON.parse(page.link().config).modelCatalog.models,[fast])
})

test('the CC Switch direct TOML parser keeps the same-origin scoped URL and selected model',
  {skip:!process.env.CC_DIRECT_PROBE}, async () => {
    const {execFileSync}=await import('node:child_process')
    const {writeFileSync}=await import('node:fs')
    const cases=[]
    for (const slug of ['grok-4.5','grok-4.6','grok-4.7',fast.model]) {
      const item={...fast,model:slug,defaultReasoningLevel:'high'}
      const page=await openPage([item],{info:{[slug]:verified}})
      await page.click('导入 CC Switch (Codex)')
      const [,level]=page.controls('select')
      level.value=slug==='grok-4.5'?'high':'xhigh'
      await page.click('确认导入 CC Switch')
      const {q,config}=page.link()
      assert.equal(q.get('configFormat'),'toml')
      const rendered=execFileSync(process.env.CC_DIRECT_PROBE,[],{input:config,encoding:'utf8'})
      assert.ok(rendered.includes('https://main.example/v1/models?carpool_models='+slug))
      assert.ok(rendered.includes('model_reasoning_effort = "' +level.value+'"'))
      assert.ok(!rendered.includes('model_catalog_json'))
      assert.ok(!rendered.includes(key))
      cases.push([slug,rendered])
    }
    if (process.env.CC_FIXTURE_OUTPUT) writeFileSync(process.env.CC_FIXTURE_OUTPUT,JSON.stringify(Object.fromEntries(cases)))
  })
