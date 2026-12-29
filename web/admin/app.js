const bridge = window.codexProxyPlugin
const $ = selector => document.querySelector(selector)
const panel = $('#panel'), modal = $('dialog')
const tabs = ['账号池','成员策略','线路授权','计费对账','系统审计']
const theme = () => { document.documentElement.dataset.theme = bridge.theme }
theme()
window.addEventListener('codex-proxy-themechange',theme)
let tab = 0, data = {}
function node(parent,tag,value,cls) {
  const n = document.createElement(tag)
  if (value != null) n.textContent = value
  if (cls) n.className = cls
  parent.append(n)
  return n
}
function button(parent,title,action,cls) {
  const b = node(parent,'button',title,cls)
  b.onclick = action
  return b
}
async function api(name,edit) {
  const req = {method:edit?'POST':'GET',path:'/api/'+name}
  if (edit) {
    req.contentType='application/json'
    req.body=new TextEncoder().encode(JSON.stringify(edit)).buffer
  }
  const res=await bridge.request(req)
  if (res.status===409) throw Error('版本已变化，请刷新后重新编辑。')
  if (res.status!==200) throw Error('请求失败（'+res.status+'）')
  return JSON.parse(new TextDecoder().decode(res.body))
}
function table(title,heads,rows,create) {
  const bar=node(panel,'div',null,'bar')
  node(bar,'h2',title)
  if(create) button(bar,'新增',create,'primary')
  const wrap=node(panel,'div',null,'grid')
  if(!rows.length) return node(wrap,'p','暂无记录')
  const t=node(wrap,'table'), header=node(node(t,'thead'),'tr'),body=node(t,'tbody')
  for (const head of heads) node(header,'th',head)
  for (const cells of rows) {
    const tr=node(body,'tr')
    for (const v of cells) {
      const td=node(tr,'td')
      if (typeof v==='function') v(td)
      else td.textContent=v??'—'
    }
  }
}
function field(label,value,options) {
  const line=node($('#editor'),'label',label)
  const n=node(line,options?'select':typeof value==='object'?'textarea':'input')
  if (options) for (const [id,name] of Object.entries(options)) node(n,'option',name).value=id
  if (typeof value==='boolean') { n.type='checkbox'; n.checked=value; return ()=>n.checked }
  if (typeof value==='number') { n.type='number'; n.step='any' }
  n.value=typeof value==='object'?JSON.stringify(value,null,2):value
  return ()=>{
    if (typeof value==='object') return JSON.parse(n.value)
    if (typeof value==='number') {
      if (!Number.isFinite(n.valueAsNumber)) throw Error('请填写数字')
      return n.valueAsNumber
    }
    return n.value.trim()
  }
}
function edit(title,build) {
  $('#editor').replaceChildren()
  $('dialog h2').textContent=title
  const error=$('[role=alert]')
  error.textContent=''
  const submit=build()
  $('#save').onclick=async()=>{
    $('#save').disabled=true
    try { await submit(); modal.close(); await load() }
    catch(e) { error.textContent=e.message }
    finally { $('#save').disabled=false }
  }
  modal.showModal()
}
$('#cancel').onclick=()=>modal.close()
const modes={quota_percent:'周额度百分比',usd_rolling_7d:'滚动 7 天 USD',unlimited:'不限额'}
const topology={exclusive:'独享',single_carpool:'单号拼车',weighted_multi:'多号加权'}
function poolEditor(id,p={}) {
  edit(id?'编辑账号池 · '+id:'新增账号池',()=>{
    const key=id?()=>id:field('宿主分组 ID','')
    const provider=field('提供方',p.provider_id??'')
    const meter=field('计量',p.metering_mode??'quota_percent',modes)
    const type=field('池类型',p.pool_topology??'exclusive',topology)
    const prior=field('每账号先验 USD（0 采用套餐先验）',p.default_account_prior_usd??0)
    const lend=field('可借给备用成员',p.allow_backup_lend??false)
    const hint=field('选择偏好',p.selection_hint??'')
    const epochs=field('账号 ID → 代次字符串（JSON，换人时递增）',p.account_epochs??{})
    return ()=>api('pools',{id:key(),version:p.version??0,value:{provider_id:provider(),metering_mode:meter(),pool_topology:type(),
      default_account_prior_usd:prior(),allow_backup_lend:lend(),selection_hint:hint(),account_epochs:epochs()}})
  })
}
function memberEditor(id,m={}) {
  edit(id?'编辑成员 · '+id:'新增成员',()=>{
    const key=id?()=>id:field('宿主身份','',Object.fromEntries(data.keys.map(k=>[k.id,k.name+' · '+k.id])))
    const name=field('显示名称',m.display_name??'')
    const enabled=field('启用',m.enabled??true)
    const allowed=field('允许快速模式',m.fast_policy?.allowed??false)
    const mode=field('快速模式',m.fast_policy?.mode??'default',{disabled:'禁用',default:'跟随客户端',enabled:'开启',timed:'定时'})
    const until=field('快速模式截止时间（毫秒，0 表示未设置）',m.fast_policy?.until_ms??0)
    const subject=field('独立预算标识',m.budget_subject??'')
    const policy=field('提供方策略（JSON）',m.provider_policies??{})
    const providers=[...new Set(Object.values(data.pools).map(p=>p.provider_id))]
    for(const provider of providers) button($('#editor'),'添加 '+provider+' 策略',()=>{
      const rows=policy()
      rows[provider]??={primary_pool_id:'',share_percent:0,is_owner:false,temporary_relax_until_ms:null,backup_pools:[],outside_pool_rolling_7d_usd_limit:null}
      $('#editor textarea').value=JSON.stringify(rows,null,2)
    })
    node($('#editor'),'p','备用池按顺序填写含 pool_id 字段的对象。')
    const grants=field('线路 ID → 授权（JSON）',{...Object.fromEntries(Object.keys(data.lines.lines).map(k=>[k,{enabled:false,expires_at_ms:null}])),...m.line_grants})
    return ()=>api('members',{id:key(),version:m.version??0,value:{display_name:name(),enabled:enabled(),budget_subject:subject()||null,
      fast_policy:{allowed:allowed(),mode:mode(),until_ms:until()||null},provider_policies:policy(),line_grants:grants()}})
  })
}
function lineEditor(id,l={}) {
  edit(id?'编辑线路 · '+id:'新增线路',()=>{
    const key=id?()=>id:field('线路 ID','')
    const name=field('线路名称',l.display_name??'')
    const enabled=field('启用',l.enabled??true),maintenance=field('维护中',l.maintenance??false)
    const note=field('备注',l.note??'')
    return ()=>api('lines',{id:'registry',version:data.lines.version,value:{lines:{...data.lines.lines,
      [key()]:{id:key(),display_name:name(),enabled:enabled(),maintenance:maintenance(),note:note()}}}})
  })
}
function priceEditor(i,p={}) {
  edit('价格覆盖',()=>{
    const provider=field('提供方',p.provider_id??''), model=field('上游模型',p.upstream_model??'')
    const tiers=field('允许的服务档位（逗号分开）',p.allowed_service_tiers?.join(',')??'default,priority')
    const long=field('检查长上下文',p.long_context_supported??false)
    const override=field('手动价格（JSON，null 采用当前价格）',p.manual_override??null)
    return ()=>{
      const rows=data.billing.rows.slice()
      rows[i]={provider_id:provider(),upstream_model:model(),allowed_service_tiers:tiers().split(',').map(x=>x.trim()),
        long_context_supported:long(),price_version:(p.price_version??0)+1,manual_override:override()}
      return api('billing',{id:'matrix',version:data.billing.version,value:{rows}})
    }
  })
}
const action=fn=>td=>button(td,'编辑',fn)
const flag=x=>x?'启用':'停用'
const date=x=>new Date(x).toLocaleString()
function render() {
  panel.replaceChildren()
  $('#metrics').replaceChildren()
  const {pools,members,accounts,keys,overview,lines,billing,audit}=data
  const pending=Object.entries(members).flatMap(([id,m])=>m.billing_pending.map(h=>[m.display_name,h.pool_id,h.request_id,
    td=>button(td,'解除暂停',()=>edit('解除暂停',()=>{
      node($('#editor'),'p',m.display_name+' · '+h.pool_id+' · '+(h.request_id??''))
      return ()=>api('billing',{id,version:m.version,value:{release:h}})
    }))]))
  for (const [title,v] of [['账号池',overview.pools],['成员',overview.members],['在途预留',overview.holds],['待结算',pending.length]]) {
    const card=node($('#metrics'),'article')
    node(card,'small',title);node(card,'strong',v)
  }
  if(tab===0) {
    table('账号池',['分组','提供方','计量','类型','账号数',''],Object.entries(pools).map(([id,p])=>
      [id,p.provider_id,modes[p.metering_mode],topology[p.pool_topology],Object.keys(p.account_epochs).length,action(()=>poolEditor(id,p))]),()=>poolEditor())
    table('宿主账号',['名称','账号 ID','提供方','分组','状态'],accounts.map(a=>[a.name,a.account_id,a.provider_id,a.group_ids.join(', '),flag(a.enabled)]))
  } else if(tab===1) {
    table('成员策略',['名称','身份 ID','提供方','快速模式','状态',''],Object.entries(members).map(([id,m])=>[m.display_name,id,
      Object.keys(m.provider_policies).join(', '),m.fast_policy.allowed?m.fast_policy.mode:'禁用',flag(m.enabled),action(()=>memberEditor(id,m))]),()=>memberEditor())
    table('宿主身份',['名称','身份 ID','分组','状态'],keys.map(k=>[k.name,k.id,k.groups.join(', '),flag(k.enabled)]))
  } else if(tab===2) {
    table('线路授权',['线路','标识','状态','备注',''],Object.entries(lines.lines).map(([id,l])=>[l.display_name,id,l.maintenance?'维护中':flag(l.enabled),l.note,action(()=>lineEditor(id,l))]),()=>lineEditor())
    table('成员授权',['成员','线路','状态','到期',''],Object.entries(members).flatMap(([id,m])=>Object.entries(m.line_grants).map(([k,g])=>[m.display_name,k,flag(g.enabled),g.expires_at_ms==null?'长期':date(g.expires_at_ms),action(()=>memberEditor(id,m))])))
  } else if(tab===3) {
    table('待结算',['成员','池','请求',''],pending)
    table('价格覆盖',['提供方','模型','所需档位','已覆盖','版本',''],billing.rows.map((p,i)=>[p.provider_id,p.upstream_model,p.allowed_service_tiers.join(', '),p.covered.join(', ')||'待核验',p.price_version,action(()=>priceEditor(i,p))]),()=>priceEditor(billing.rows.length))
    table('独立周期',['账号','重置时间','容量 USD','已用 %','站外 pp'],Object.entries(overview.ledgers).map(([id,c])=>[id,c?date(c.reset):null,c?.capacity.toFixed(2),c?.used,c?.unattributed_external.toFixed(2)]))
  } else table('今日审计 · UTC',['时间','操作','对象','版本'],audit.entries.slice().reverse().map(a=>[date(a.at),a.route,a.id,a.version]))
}
async function load() {
  $('#status').className=''
  $('#status').textContent='正在读取宿主数据…'
  try {
    const names=['overview','pools','members','lines','billing','audit','accounts','keys']
    data=Object.fromEntries(await Promise.all(names.map(async n=>[n,await api(n)])))
    render()
    $('#status').textContent='最近刷新　'+date(Date.now())
  } catch(e) { $('#status').className='error'; $('#status').textContent=e.message }
}
tabs.forEach((t,i)=>{
  const b=button($('nav'),t,()=>{
    tab=i
    for (const child of $('nav').children) child.setAttribute('aria-selected',String(child===b))
    if(data.overview) render()
  })
  b.setAttribute('aria-selected',String(i===0))
})
$('#sync').onclick=load
load()
