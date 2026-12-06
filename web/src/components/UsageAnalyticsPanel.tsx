// CC Switch usage-page patterns adapted to Relay's server-scoped data.
import { useEffect, useMemo, useState } from "react";
import { Activity, BarChart3, CalendarDays, RefreshCw } from "lucide-react";
import { Area, AreaChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import { fetchAdminUsageCost, fetchUsageAnalytics, type UsageAnalytics, type UsageCost, type UsageDiagnostic, type UsageGroup } from "../api";
import { fmtInt, formatTokensCompact } from "../ccSwitchUsageFormat";
import "./usageAnalytics.css";

type Metric = "tokens" | "requests" | "credits";
const metrics: {id:Metric;label:string}[] = [{id:"tokens",label:"Tokens"},{id:"requests",label:"请求数"},{id:"credits",label:"实扣积分"}];
const fmt = (n:number|null|undefined) => n == null ? "未知" : fmtInt(n);
const rate = (r:UsageGroup) => r.measured-r.cancelled>0 ? (100*r.successful/(r.measured-r.cancelled)).toFixed(1)+"%" : "未知";
const duration = (n:number|null) => n==null?"未知":fmtInt(Math.round(n))+" ms";
const speed = (n:number|null) => n==null?"未知":n.toFixed(1)+" t/s";
const dayText = (day:number) => new Date(day*86400000).toISOString().slice(0,10);
const outcome = (s:string) => (({success:"成功",failed:"失败",incomplete:"未完整",cancelled:"客户端取消"} as Record<string,string>)[s]??"历史未知");
function amount(r:UsageGroup,metric:Metric) { return metric==="tokens"?r.input+r.output:r[metric]; }
function Ranking({title,rows,metric}:{title:string;rows:UsageGroup[];metric:Metric}) {
  const ranked=[...rows].sort((a,b)=>amount(b,metric)-amount(a,metric)).slice(0,15);
  const max=ranked.length?amount(ranked[0],metric)||1:1;
  return <section className="card"><h3>{title}</h3><div className="usage-rank">{ranked.map((r,i)=><div key={r.label}>
    <div className="usage-rank-title"><span title={r.label}>{i+1}. {r.label==="unknown"?"未知供应商/渠道":r.label}</span><strong>{fmtInt(amount(r,metric))}</strong></div>
    <div className="usage-rank-track"><span style={{width:(100*amount(r,metric)/max)+"%"}}/></div>
    <small>请求 {fmtInt(r.requests)} · 成功率 {rate(r)}</small>
  </div>)}{!ranked.length&&<small>暂无记录</small>}</div></section>;
}
function Heatmap({data}:{data:UsageAnalytics}) {
  const count=new Map(data.trend.map(r=>[Number(r.label),r.requests]));
  const max=Math.max(1,...count.values());
  const start=data.start_day-((data.start_day+4)%7);
  const cells=Array.from({length:data.end_day-start+1},(_,i)=>start+i);
  return <section className="card"><h3><CalendarDays size={16}/> 使用热力图</h3><div className="usage-heat-scroll"><div className="usage-heat">
    {cells.map(day=>{const valid=day>=data.start_day;const n=count.get(day)??0;return <div key={day}
      className="usage-heat-cell" style={{visibility:valid?"visible":"hidden",background:n?"var(--primary)":"var(--border)",opacity:n?0.22+0.78*n/max:0.6}}
      title={dayText(day)+": "+fmtInt(n)+" 次请求"} aria-label={dayText(day)+": "+n+" 次请求"}/>;})}
  </div></div><small>UTC 日期 · 颜色深浅表示请求数 · 空白日期为 0 次</small></section>;
}
function Diagnostics({logs}:{logs:UsageDiagnostic[]}) {
  const [search,setSearch]=useState("");const [filter,setFilter]=useState("all");const [selected,setSelected]=useState<string|null>(null);
  const rows=logs.filter(r=>(filter==="all"||r.outcome===filter)&&[r.model,r.provider,r.id].join(" ").toLowerCase().includes(search.toLowerCase()));
  const detail=rows.find(r=>r.id===selected);
  return <section className="card"><h3>请求诊断</h3><div className="usage-controls">
    <input placeholder="搜索模型 / 供应商 / 请求 ID" value={search} onChange={e=>setSearch(e.target.value)}/>
    <select value={filter} onChange={e=>setFilter(e.target.value)}><option value="all">所有状态</option>{["success","failed","incomplete","cancelled",""].map(s=><option key={s} value={s}>{outcome(s)}</option>)}</select>
  </div><small>最近 100 笔结算记录 · 不包含密钥、提示词或工具参数</small>
  <div className="table-wrap"><table className="data-table"><thead><tr>{["时间","模型 / 供应商","状态","输入","输出","缓存读","缓存写","首字","耗时","积分","详情"].map(s=><th key={s}>{s}</th>)}</tr></thead>
  <tbody>{rows.map(r=><tr key={r.id}><td>{new Date(r.created_at*1000).toLocaleString()}</td><td title={r.model}>{r.model}<br/><small>{r.provider||"未知"}</small></td><td>{outcome(r.outcome)}</td><td>{fmt(r.input)}</td><td>{fmt(r.output)}</td><td>{fmt(r.cache_read)}</td><td>{fmt(r.cache_write)}</td><td>{duration(r.first_token_ms)}</td><td>{duration(r.latency_ms)}</td><td>{fmt(r.credits)}</td><td><button className="btn btn-sm" onClick={()=>setSelected(selected===r.id?null:r.id)}>查看</button></td></tr>)}</tbody></table></div>
  {!rows.length&&<p>暂无匹配记录</p>}
  {detail&&<div className="usage-detail"><strong>请求 {detail.id}</strong><p>状态：{outcome(detail.outcome)} · 用量：{detail.reported_usage===null?"未知":detail.reported_usage?"上游上报":"估算或未上报"}</p><p>诊断：{detail.outcome==="failed"?"请求未成功完成；检查上游连接、协议或结算日志。":detail.outcome==="cancelled"?"客户端在完成前断开。":detail.outcome==="incomplete"?"上游返回未完整结果。":"无额外错误详情。"}</p></div>}
  </section>;
}
export function UsageAnalyticsPanel({jwt,adminKey}:{jwt:string;adminKey:string}) {
  const [days,setDays]=useState(30);const [metric,setMetric]=useState<Metric>("tokens");const [refresh,setRefresh]=useState(0);
  const [data,setData]=useState<UsageAnalytics|null>(null);const [cost,setCost]=useState<UsageCost|null>(null);const [error,setError]=useState("");const [costError,setCostError]=useState("");const [loading,setLoading]=useState(false);
  useEffect(()=>{let alive=true;setData(null);setCost(null);setError("");setCostError("");
    if(!jwt&&!adminKey){setLoading(false);return;}setLoading(true);
    fetchUsageAnalytics(jwt,adminKey,days).then(async r=>{if(!alive)return;setData(r);setLoading(false);
      if(r.scope==="all"){try{const c=await fetchAdminUsageCost(jwt,adminKey,days);if(alive)setCost(c);}catch{if(alive)setCostError("成本接口不可用");}}
    }).catch(e=>{if(alive){setError(String(e.message||e));setLoading(false);}});return()=>{alive=false;};
  },[jwt,adminKey,days,refresh]);
  const trend=useMemo(()=>{if(!data)return [];const map=new Map(data.trend.map(r=>[Number(r.label),r]));return Array.from({length:data.end_day-data.start_day+1},(_,i)=>{const day=data.start_day+i;const r=map.get(day);return {date:dayText(day).slice(5),tokens:(r?.input??0)+(r?.output??0),requests:r?.requests??0,credits:r?.credits??0};});},[data]);
  const s=data?.summary;
  return <div className="usage-page"><section className="card"><div className="card-header"><h3 className="card-title"><Activity size={17}/> 用量中心 {data&&"· "+(data.scope==="all"?"全站":"个人")}</h3><div className="usage-controls">
    {[7,30,90].map(d=><button key={d} className={"btn btn-sm "+(days===d?"btn-primary":"")} onClick={()=>setDays(d)}>{d} 天</button>)}<button className="btn btn-sm" disabled={loading} onClick={()=>setRefresh(v=>v+1)}><RefreshCw size={13}/>刷新</button></div></div>
    {!jwt&&!adminKey?<p>请登录后查看用量。</p>:loading?<p>正在读取统计…</p>:error?<p role="alert">{error}</p>:null}
    {s&&<div className="usage-kpis">{[["请求数",fmt(s.requests)],["输入 Tokens",fmt(s.input)],["输出 Tokens",fmt(s.output)],["缓存读取",fmt(s.cache_read)],["缓存写入",fmt(s.cache_write)],["实扣积分",fmt(s.credits)],["成功率（排除取消）",rate(s)],["平均首字延迟",duration(s.avg_first_token_ms)],["平均生成速度",speed(s.avg_tokens_per_second)],["平均耗时",duration(s.avg_latency_ms)]].map(([label,value])=><div key={label}><small>{label}</small><strong>{value}</strong></div>)}</div>}
    {s&&<small>观测覆盖 {fmt(s.measured)} / {fmt(s.requests)} · 上游用量上报 {fmt(s.reported_usage)} 笔 · 缓存为输入的子项，不重复累加；未知历史不计入成功率。短输出或突发传输不计入速度。</small>}
    </section>{data&&<>
      {data.scope==="all"&&<section className="card"><h3>管理员 · 成本对账</h3><div className="usage-kpis"><div><small>上游上报成本（USD）</small><strong>{cost?.reported_cost_usd_micros==null?"未知":"$"+(cost.reported_cost_usd_micros/1e6).toFixed(6)}</strong></div><div><small>用户实扣积分</small><strong>{fmt(cost?.credits)}</strong></div><div><small>成本覆盖</small><strong>{cost?fmt(cost.cost_reported_requests)+"/"+fmt(cost.requests):"未知"}</strong></div></div><small>{costError||"仅展示已上报的成本，不代表全部渠道真实账单；不把积分换算成上游成本。"}</small></section>}
      <section className="card"><div className="card-header"><h3 className="card-title"><BarChart3 size={17}/> 用量趋势</h3><div className="usage-controls">{metrics.map(m=><button className={"btn btn-sm "+(metric===m.id?"btn-primary":"")} key={m.id} onClick={()=>setMetric(m.id)}>{m.label}</button>)}</div></div>
      <div style={{height:220,minWidth:0}}><ResponsiveContainer width="100%" height="100%"><AreaChart data={trend}><CartesianGrid strokeDasharray="3 3" opacity={0.2}/><XAxis dataKey="date" minTickGap={18}/><YAxis width={60} tickFormatter={v=>formatTokensCompact(v)}/><Tooltip formatter={v=>fmtInt(Number(v))}/><Area type="monotone" dataKey={metric} name={metrics.find(m=>m.id===metric)?.label} stroke="var(--primary)" fill="var(--primary)" fillOpacity={0.15}/></AreaChart></ResponsiveContainer></div></section>
      <Heatmap data={data}/><div className="usage-grid"><Ranking title="模型消耗排行" rows={data.models} metric={metric}/><Ranking title="供应商消耗排行" rows={data.providers} metric={metric}/></div>
      {data.scope==="all"&&<section className="card"><h3>渠道运行统计</h3><div className="table-wrap"><table className="data-table"><thead><tr>{["渠道","请求数","成功率","失败","首字","耗时","速度"].map(v=><th key={v}>{v}</th>)}</tr></thead><tbody>{data.channels.map(r=><tr key={r.label}><td>{r.label}</td><td>{fmt(r.requests)}</td><td>{rate(r)}</td><td>{fmt(r.failed)}</td><td>{duration(r.avg_first_token_ms)}</td><td>{duration(r.avg_latency_ms)}</td><td>{speed(r.avg_tokens_per_second)}</td></tr>)}</tbody></table></div><small>历史运行统计不等于实时探活；请在渠道 Key 池中进行实时检测和调整价格。</small></section>}
      <Diagnostics key={data.scope+":"+days+":"+refresh} logs={data.logs}/>
    </>}</div>;
}
