// Usage metric selector inspired by CC Switch UsageHero/UsageTrendChart.
import { useMemo, useState } from "react";
import { Bar, BarChart, CartesianGrid, ResponsiveContainer, Tooltip, XAxis, YAxis } from "recharts";
import type { UsageItem } from "../api";
import { fmtInt, formatTokensCompact } from "../ccSwitchUsageFormat";

type Metric = "tokens" | "requests" | "credits";
const METRICS: { id: Metric; label: string }[] = [
  { id: "tokens", label: "Tokens" },
  { id: "requests", label: "请求数" },
  { id: "credits", label: "实扣积分" },
];

export function UsageOverviewChart({ usage }: { usage: UsageItem[] }) {
  const [metric, setMetric] = useState<Metric>("tokens");
  const rows = useMemo(() => {
    const grouped = new Map<string, { model: string; input: number; output: number; tokens: number; requests: number; credits: number }>();
    for (const u of usage) {
      const row = grouped.get(u.model) ?? { model: u.model, input: 0, output: 0, tokens: 0, requests: 0, credits: 0 };
      row.input += u.prompt_tokens;
      row.output += u.completion_tokens;
      row.tokens = row.input + row.output;
      row.requests += 1;
      row.credits += u.credits_charged;
      grouped.set(u.model, row);
    }
    return [...grouped.values()].sort((a,b) => b[metric] - a[metric]);
  }, [usage, metric]);
  const total = rows.reduce((n,row) => n + row[metric], 0);
  return (
    <>
      <div style={{display:"flex",flexWrap:"wrap",gap:8,alignItems:"center",marginBottom:12}}>
        {METRICS.map(m => (
          <button key={m.id} type="button" aria-pressed={metric === m.id}
            className={metric === m.id ? "btn btn-sm btn-primary" : "btn btn-sm"}
            onClick={() => setMetric(m.id)}>{m.label}</button>
        ))}
        <span className="mono" title={fmtInt(total)} style={{marginInlineStart:"auto"}}>
          {metric === "tokens" ? formatTokensCompact(total) : fmtInt(total)}
        </span>
      </div>
      <div style={{height:Math.max(200,Math.min(440,rows.length * 35 + 45)),width:"100%",minWidth:0}}>
        <ResponsiveContainer width="100%" height="100%">
          <BarChart data={rows.slice(0,10)} layout="vertical" margin={{left:0,right:12}}>
            <CartesianGrid strokeDasharray="3 3" stroke="var(--border)" horizontal={false}/>
            <XAxis type="number" tickFormatter={v => metric === "tokens" ? formatTokensCompact(v) : fmtInt(v)}
              tick={{fontSize:11,fill:"var(--text-muted)"}}/>
            <YAxis dataKey="model" type="category" width={124} tickFormatter={v => String(v).length > 18 ? String(v).slice(0,17)+"…" : String(v)}
              tick={{fontSize:11,fill:"var(--text-muted)"}}/>
            <Tooltip formatter={v => fmtInt(v)} />
            {metric === "tokens" ? <>
              <Bar dataKey="input" name="输入" stackId="tokens" fill="#6366f1"/>
              <Bar dataKey="output" name="输出" stackId="tokens" fill="#10b981" radius={[0,4,4,0]}/>
            </> : <Bar dataKey={metric} name={metric === "requests" ? "请求数" : "实扣积分"} fill="#6366f1" radius={[0,4,4,0]}/>}
          </BarChart>
        </ResponsiveContainer>
      </div>
      <p style={{color:"var(--text-muted)",fontSize:12,marginTop:8}}>
        基于后端返回的最近 {usage.length} 条个人记录；图表展示前 10 个模型，不代表全站或全部历史。
      </p>
    </>
  );
}
