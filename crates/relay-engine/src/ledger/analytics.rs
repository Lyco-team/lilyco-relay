//! Server-owned usage observations. No prompts, tool arguments, URLs or credentials.
use super::{RelayLedger, col_str, col_u64, map_db, now_unix};
use relay_core::RelayError;
use serde::Serialize;
use serde_json::{Value, json};
use turso::Row;

#[derive(Debug, Clone)]
pub struct RouteIdentity {
    pub provider: String,
    pub channel_id: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct UsageObservation {
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub cost_usd_micros: Option<u64>,
    pub reported: bool,
}

impl UsageObservation {
    /// CC Switch parser normalizes cache aliases. Missing metrics stay unknown.
    /// Only OpenRouter explicitly reports USD usage.cost; no inferred vendor prices.
    pub fn from_response(value: &Value, provider: Option<&str>) -> Self {
        let body = if value["response"].is_object() { &value["response"] } else { value };
        let normalized = relay_protocol::cc_switch::unwrap_chat_completion_envelope(body.clone());
        let counts = relay_protocol::cc_switch::parse_usage(&normalized);
        let u = &normalized["usage"];
        let cache_read_known = [
            "/cache_read_input_tokens", "/input_tokens_details/cached_tokens",
            "/prompt_tokens_details/cached_tokens", "/prompt_cache_hit_tokens",
        ].iter().any(|k| u.pointer(k).and_then(Value::as_u64).is_some())
            || normalized["usageMetadata"].get("cachedContentTokenCount").is_some();
        let cache_write_known = [
            "/cache_creation_input_tokens", "/input_tokens_details/cache_write_tokens",
            "/prompt_tokens_details/cache_write_tokens",
        ].iter().any(|k| u.pointer(k).and_then(Value::as_u64).is_some());
        let cost_usd_micros = if provider == Some("openrouter") {
            u["cost"].as_f64().filter(|v| v.is_finite() && *v >= 0.0 && *v <= 1_000_000.0)
                .map(|v| (v * 1_000_000.0).round() as u64)
        } else { None };
        Self {
            cache_read: counts.as_ref().filter(|_| cache_read_known).map(|v| v.cache_read),
            cache_write: counts.as_ref().filter(|_| cache_write_known).map(|v| v.cache_write),
            cost_usd_micros,
            reported: counts.is_some(),
        }
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct RequestTiming {
    pub latency_ms: Option<u64>,
    pub first_token_ms: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
pub enum RequestOutcome { Success, Failed, Incomplete, Cancelled }
impl RequestOutcome {
    pub fn as_str(self) -> &'static str {
        match self { Self::Success=>"success", Self::Failed=>"failed", Self::Incomplete=>"incomplete", Self::Cancelled=>"cancelled" }
    }
}
#[derive(Debug, Clone)]
pub struct RequestMetrics {
    pub route: Option<RouteIdentity>,
    pub usage: UsageObservation,
    pub timing: RequestTiming,
    pub outcome: RequestOutcome,
}

fn optional_u64(row: &Row, i: usize) -> Option<u64> {
    match row.get_value(i) { Ok(turso::Value::Integer(v)) if v >= 0 => Some(v as u64), _ => None }
}
fn optional_float(row: &Row, i: usize) -> Option<f64> {
    match row.get_value(i) { Ok(turso::Value::Real(v)) if v.is_finite() => Some(v), Ok(turso::Value::Integer(v)) => Some(v as f64), _ => None }
}

#[derive(Serialize)]
struct UsageGroup {
    label: String,
    requests: u64,
    input: u64,
    output: u64,
    credits: u64,
    cache_read: Option<u64>,
    cache_write: Option<u64>,
    measured: u64,
    successful: u64,
    failed: u64,
    incomplete: u64,
    cancelled: u64,
    reported_usage: u64,
    avg_latency_ms: Option<f64>,
    avg_first_token_ms: Option<f64>,
    avg_tokens_per_second: Option<f64>,
}

const AGG: &str = "COUNT(*), COALESCE(SUM(l.prompt_tokens),0), COALESCE(SUM(l.completion_tokens),0),
 COALESCE(SUM(l.credits_charged),0), SUM(m.cache_read), SUM(m.cache_write),
 COUNT(m.id), COALESCE(SUM(CASE WHEN m.outcome='success' THEN 1 ELSE 0 END),0),
 COALESCE(SUM(CASE WHEN m.outcome='failed' THEN 1 ELSE 0 END),0),
 COALESCE(SUM(CASE WHEN m.outcome='incomplete' THEN 1 ELSE 0 END),0),
 COALESCE(SUM(CASE WHEN m.outcome='cancelled' THEN 1 ELSE 0 END),0),
 COALESCE(SUM(m.reported_usage),0), AVG(m.latency_ms), AVG(m.first_token_ms),
 AVG(CASE WHEN m.outcome='success' AND m.reported_usage=1 AND l.completion_tokens>=100
 AND m.latency_ms-m.first_token_ms>=100
 AND 1000.0*l.completion_tokens/(m.latency_ms-m.first_token_ms)<=10000
 THEN 1000.0*l.completion_tokens/(m.latency_ms-m.first_token_ms) END)";
const FROM: &str = " FROM relay_usage_logs l LEFT JOIN relay_request_metrics m ON l.id=m.id
 WHERE (?1 IS NULL OR l.username=?1) AND l.created_unix>=?2";

#[derive(Clone, Copy)]
enum Group { Total, Day, Model, Provider, Channel }
impl Group {
    fn sql(self) -> (&'static str,&'static str) {
        match self {
            Self::Total => ("'total'",""),
            Self::Day => ("CAST(l.created_unix/86400 AS INTEGER)", " GROUP BY 1 ORDER BY 1"),
            Self::Model => ("l.model"," GROUP BY 1 ORDER BY SUM(l.prompt_tokens+l.completion_tokens) DESC LIMIT 50"),
            Self::Provider => ("COALESCE(m.provider,'unknown')"," GROUP BY 1 ORDER BY SUM(l.prompt_tokens+l.completion_tokens) DESC LIMIT 50"),
            Self::Channel => ("COALESCE(m.channel_id,'unknown')"," GROUP BY 1 ORDER BY 2 DESC LIMIT 100"),
        }
    }
}

impl RelayLedger {
    async fn usage_groups(&self, owner: Option<&str>, since: i64, group: Group) -> Result<Vec<UsageGroup>, RelayError> {
        let conn = self.conn()?;
        let (label, suffix)=group.sql();
        // Fixed, internal group expressions only; user scope and time are bound parameters.
        let sql=format!("SELECT {label}, {AGG}{FROM}{suffix}");
        let mut rows=conn.query(sql,(owner,since)).await.map_err(map_db)?;
        let mut result=Vec::new();
        while let Some(row)=rows.next().await.map_err(map_db)? {
            result.push(UsageGroup {
                label:col_str(&row,0),requests:col_u64(&row,1),input:col_u64(&row,2),
                output:col_u64(&row,3),credits:col_u64(&row,4),cache_read:optional_u64(&row,5),
                cache_write:optional_u64(&row,6),measured:col_u64(&row,7),successful:col_u64(&row,8),
                failed:col_u64(&row,9),incomplete:col_u64(&row,10),cancelled:col_u64(&row,11),
                reported_usage:col_u64(&row,12),avg_latency_ms:optional_float(&row,13),
                avg_first_token_ms:optional_float(&row,14),avg_tokens_per_second:optional_float(&row,15),
            });
        }
        Ok(result)
    }

    /// Scope is determined exclusively by authenticated server handlers.
    pub async fn usage_analytics(&self, owner: Option<&str>, days: u32) -> Result<Value,RelayError> {
        let conn = self.conn()?;
        let owner=owner.map(|s|s.trim().to_ascii_lowercase());
        let scope=owner.as_deref();
        let days=days.clamp(1,90);
        let today=now_unix()/86400;
        let since=(today-i64::from(days)+1)*86400;
        let total=self.usage_groups(scope,since,Group::Total).await?;
        let trend=self.usage_groups(scope,since,Group::Day).await?;
        let models=self.usage_groups(scope,since,Group::Model).await?;
        let providers=self.usage_groups(scope,since,Group::Provider).await?;
        let channels=if scope.is_none() { self.usage_groups(scope,since,Group::Channel).await? } else { Vec::new() };
        let mut rows=conn.query(format!("SELECT l.id,l.model,l.created_unix,l.prompt_tokens,l.completion_tokens,l.credits_charged,m.outcome,m.provider,m.cache_read,m.cache_write,m.latency_ms,m.first_token_ms,m.reported_usage{FROM} ORDER BY l.created_unix DESC,l.id DESC LIMIT 100"),(scope,since)).await.map_err(map_db)?;
        let mut logs=Vec::new();
        while let Some(row)=rows.next().await.map_err(map_db)? {
            logs.push(json!({"id":col_str(&row,0),"model":col_str(&row,1),"created_at":col_u64(&row,2),
                "input":col_u64(&row,3),"output":col_u64(&row,4),"credits":col_u64(&row,5),
                "outcome":col_str(&row,6),"provider":col_str(&row,7),"cache_read":optional_u64(&row,8),
                "cache_write":optional_u64(&row,9),"latency_ms":optional_u64(&row,10),
                "first_token_ms":optional_u64(&row,11),"reported_usage":optional_u64(&row,12).map(|v|v==1)}));
        }
        Ok(json!({"ok":true,"scope":if scope.is_none(){"all"}else{"own"},"days":days,
            "start_day":since/86400,"end_day":today,"summary":total.first(),"trend":trend,
            "models":models,"providers":providers,"channels":channels,"logs":logs}))
    }

    /// This data must only be returned from an independently admin-authenticated route.
    pub async fn admin_usage_cost(&self,days:u32)->Result<Value,RelayError>{
        let conn = self.conn()?;
        let since=(now_unix()/86400-i64::from(days.clamp(1,90))+1)*86400;
        let mut rows=conn.query("SELECT COUNT(*), COUNT(m.cost_usd_micros), SUM(m.cost_usd_micros),
            COALESCE(SUM(l.credits_charged),0) FROM relay_usage_logs l LEFT JOIN relay_request_metrics m ON l.id=m.id WHERE l.created_unix>=?1",[since]).await.map_err(map_db)?;
        let row=rows.next().await.map_err(map_db)?.ok_or_else(||RelayError::Storage("cost aggregate unavailable".into()))?;
        Ok(json!({"ok":true,"requests":col_u64(&row,0),"cost_reported_requests":col_u64(&row,1),
            "reported_cost_usd_micros":optional_u64(&row,2),"credits":col_u64(&row,3)}))
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn analytics_preserves_unknowns_and_owner_scope() {
        let db=RelayLedger::open(":memory:").await.unwrap();
        let now=now_unix();
        db.conn().unwrap().execute("INSERT INTO relay_usage_logs(id,username,key_id,model,prompt_tokens,completion_tokens,credits_charged,status,created_unix) VALUES ('fixture-a','alice','fixture','model-a',100,200,3,'settled',?1),('fixture-b','bob','fixture','model-b',30,40,4,'settled',?1)",[now]).await.unwrap();
        db.conn().unwrap().execute("INSERT INTO relay_request_metrics(id,provider,channel_id,outcome,latency_ms,first_token_ms,cache_read,cache_write,cost_usd_micros,reported_usage) VALUES ('fixture-a','openrouter','fixture-channel','success',2100,100,25,0,4200,1)",()).await.unwrap();
        let own=db.usage_analytics(Some("alice"),30).await.unwrap();
        assert_eq!(own["summary"]["requests"],1);
        assert_eq!(own["summary"]["cache_read"],25);
        assert_eq!(own["summary"]["avg_tokens_per_second"],100.0);
        assert_eq!(own["providers"][0]["label"],"openrouter");
        assert!(own["channels"].as_array().unwrap().is_empty());
        assert!(!own.to_string().contains("cost_usd"));
        assert!(!own.to_string().contains("model-b"));
        let other=db.usage_analytics(Some("bob"),30).await.unwrap();
        assert!(other["summary"]["cache_read"].is_null());
        assert_eq!(other["summary"]["measured"],0);
        let all=db.usage_analytics(None,30).await.unwrap();
        assert_eq!(all["summary"]["requests"],2);
        assert_eq!(all["summary"]["measured"],1);
        let cost=db.admin_usage_cost(30).await.unwrap();
        assert_eq!(cost["cost_reported_requests"],1);
        assert_eq!(cost["reported_cost_usd_micros"],4200);
    }
}
