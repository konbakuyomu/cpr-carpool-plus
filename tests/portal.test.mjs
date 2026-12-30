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

// Run the page entry point and capture only what a user can launch or copy.
async function openPage(models, options = {}) {
  const nodes = new Map()
  function element(tag) {
    const children = []
    return {
      tag, dataset: {}, style: { setProperty(){} },
      classList: { add(){}, remove(){}, toggle(){}, contains(){ return false } },
      append: child => children.push(child), prepend: child => children.unshift(child),
      replaceChildren(){ children.length = 0 }, focus(){}, scrollIntoView(){}, remove(){},
      all(){ return [this, ...children.flatMap(c => c.all())] },
      querySelector(tag){ return this.all().find(c => c.tag === tag) }
    }
  }
  const get = id => {
    if (!nodes.has(id)) nodes.set(id, element(id))
    return nodes.get(id)
  }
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
    if (path === '/carpool-usage/api/codex-models') {
      if (options.wait) await options.wait
      return Response.json({ models }, { status: options.status ?? 200 })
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
    weekly_used_percent: [11], ledger_stale: false }
  const open = p => openPage([], { changed:{ ...receipt, providers:{ openai:[p] } } })
  const fresh = await open(pool)
  assert.match(fresh.labels(), /官方周额度.*已用 11%.*剩余 89%/)
  assert.match(fresh.labels(), /我的可用预算.*85\.5%.*\$1509\.42/)
  assert.match(fresh.labels(), /我的临时预留.*\$4\.42/)
  assert.doesNotMatch(fresh.labels(), /对账延迟/)
  const stale = await open({ ...pool, weekly_used_percent:[0, null, 100], ledger_stale:true })
  assert.match(stale.labels(), /已用 0%.*暂无数据.*已用 100%/)
  assert.match(stale.labels(), /对账延迟/)
  assert.doesNotMatch(stale.status(), /已同步/)
  const unlimited = await open({ pool_name:'Other', metering_mode:'unlimited', remaining_usd:null })
  assert.match(unlimited.labels(), /不限/)
  assert.doesNotMatch(unlimited.labels(), /官方周额度|临时预留|undefined|NaN/)
})

test('Codex import includes the member catalog and preserves the selected route and key', async () => {
  const other = { model:'gpt-test', displayName:'测试', reasoningLevels:['medium','high'] }
  const preferred = { model:'gpt-6.2-sol', contextWindow:500000 }
  const page = await openPage([other, preferred])
  for (const [index, host] of ['main','edge'].entries()) {
    await page.click('导入 CC Switch (Codex)', index)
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
    assert.ok(payload.config.includes('model_catalog_url = "' + base + '/models"'))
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
    assert.equal(page.window.location.href, undefined)
    assert.match(page.status(), /重试|没有可导入|验证|过长/)
  }
})

test('copy and Grok still work without requesting a model list', async () => {
  const page = await openPage([])
  await page.click('复制 Codex 配置')
  assert.match(page.copied(), /\[features\]\napi_key_model_discovery = true/)
  assert.match(page.copied(), /model = "gpt-6.2-sol"/)
  await page.click('导入 CC Switch (Grok)', 1)
  const { q, config } = page.link()
  assert.equal(q.get('configFormat'), 'toml')
  assert.equal(q.get('app'), 'grokbuild')
  assert.equal(q.get('model'), 'grok-4.7')
  assert.match(config, /base_url = "https:\/\/edge.example\/v1"/)
  await page.click('复制 Grok 配置', 1)
  assert.equal(page.copied(), config)
  assert.ok(page.requests.every(([url]) => !url.endsWith('codex-models')))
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
