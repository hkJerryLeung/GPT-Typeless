import { useRef, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import type { DictationResult, HistorySnapshot, HistoryMutation, TranscriptionHistory } from "../types";

export function useTranscriptionHistory() {
  const [history, setHistory] = useState<TranscriptionHistory[]>([]);
  const current = useRef<HistorySnapshot>({ entries: [], version: "" });
  const reads = useRef(0);
  const invalidateReads = () => { reads.current++; };
  const publish = (value: HistorySnapshot) => {
    invalidateReads();
    current.current = value;
    setHistory(value.entries);
  };
  const refreshHistory = async (result?: DictationResult) => {
    if (result) {
      const saved = result.history;
      // History was disabled or the native write failed. The result itself is
      // still available to copy, but it must never appear in the saved list.
      if (!saved) return;
      if (saved.previous_version === current.current.version) {
        const { id, timestamp, duration, version } = saved;
        const { text, raw_text, app_name, mode } = result;
        const item = { id, timestamp, duration, text, raw_text, app_name, mode };
        const entries = [item, ...current.current.entries].slice(0, 1000);
        entries.sort((a, b) => b.timestamp - a.timestamp);
        publish({ entries, version });
        return;
      }
    }
    const ticket = ++reads.current;
    try {
      const latest = await invoke<HistorySnapshot>("get_transcription_history");
      if (ticket === reads.current) publish(latest);
    } catch (error) {
      if (ticket === reads.current) throw error;
    }
  };
  const change = async (
    command: "clear_all_history" | "update_history_item" | "delete_history_item",
    args: Record<string, string>,
    apply: (entries: TranscriptionHistory[]) => TranscriptionHistory[],
  ) => {
    const before = current.current;
    if (!before.version) throw new Error("歷史記錄尚未載入。");
    const outcome = await invoke<HistoryMutation>(command, { ...args, expectedVersion: before.version });
    if (before !== current.current) {
      await refreshHistory();
    } else if (outcome.status === "saved") {
      publish({ version: outcome.version, entries: apply(before.entries) });
    } else {
      publish(outcome.current);
    }
    if (outcome.status === "changed") {
      throw new Error("歷史記錄已有更新，操作未執行。請先核對最新內容。");
    }
  };
  return {
    history, refreshHistory, invalidateReads,
    clearHistory: () => change("clear_all_history", {}, () => []),
    deleteHistory: (id: string) => change("delete_history_item", { id }, rows => rows.filter(row => row.id !== id)),
    updateHistory: (id: string, text: string) => change("update_history_item", { id, text },
      rows => rows.map(row => row.id === id ? { ...row, text } : row)),
  };
}
