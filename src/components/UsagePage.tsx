import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { ApiUsageReport, ApiUsageRow } from "../types";

const usd = new Intl.NumberFormat("en-US", { minimumFractionDigits: 2, maximumFractionDigits: 4 });
const count = new Intl.NumberFormat("zh-HK");
const providers: Record<ApiUsageRow["provider"], string> = {
  openai: "ChatGPT",
  gemini: "Gemini",
  custom: "自訂 API",
};

function amount(value: number) {
  return value > 0 && value < 0.0001 ? "< US$0.0001" : `US$${usd.format(value)}`;
}

export function UsagePage({ visible }: { visible: boolean }) {
  const [report, setReport] = useState<ApiUsageReport | null>(null);
  const [error, setError] = useState(false);
  const [refresh, setRefresh] = useState(0);
  const reload = () => setRefresh(previous => previous + 1);
  const allUnpriced = !!report?.rows.length && report.rows.every(row => row.unpriced_requests === row.requests);

  useEffect(() => {
    if (!visible) return;
    let disposed = false;
    setError(false);
    void invoke<ApiUsageReport>("get_api_usage").then(value => {
      if (!disposed) setReport(value);
    }).catch(() => {
      if (!disposed) setError(true);
    });
    return () => { disposed = true; };
  }, [refresh, visible]);

  return <>
    <header className="page-heading"><h1>用量與費用</h1></header>
    {error && <p className="inline-error" role="alert">未能讀取用量記錄。 <button className="text-button" onClick={reload}>重試</button></p>}
    {!report && !error && <p className="hint" role="status">正在載入用量…</p>}
    {report && <>
      <section className="cost-summary" aria-label="累計估算費用">
        <h2>累計估算</h2>
        <strong>{allUnpriced ? "未能估算" : amount(report.total_usd)}</strong>
        <p>由呢個版本開始，記錄此 Mac 嘅 API 用量。</p>
      </section>
      {report.unsaved && <p className="inline-error" role="alert">部分用量暫時未能儲存。 <button className="text-button" onClick={reload}>重試</button></p>}
      {report.unpriced_requests > 0 && <p className="cost-note">另有 {count.format(report.unpriced_requests)} 次請求未能估算。</p>}
      {report.rows.length ? <div className="cost-breakdown">
        <table aria-label="各模型嘅用量與費用">
          <thead><tr><th scope="col">模型</th><th scope="col">請求</th><th scope="col">估算費用</th></tr></thead>
          <tbody>{report.rows.map(row => <tr key={`${row.provider}:${row.model}`}>
            <th scope="row">{row.model}<small>{providers[row.provider]}</small></th>
            <td>{count.format(row.requests)}</td>
            <td>{row.unpriced_requests === row.requests ? "未能估算" : amount(row.estimated_usd)}</td>
          </tr>)}</tbody>
        </table>
      </div> : <p className="cost-note">用 API 金鑰完成請求後，用量就會顯示喺度。</p>}
      <p className="cost-note">按模型嘅標準付費單價估算。免費額度、折扣同網上搜尋附加費以供應商帳單為準。</p>
    </>}
  </>;
}
