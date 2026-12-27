import { useLayoutEffect, useMemo, useRef, useState } from "react";
import { BookOpen, FileUp, Pencil, Plus, Search, TextQuote, Trash2 } from "lucide-react";
import type { DictionaryEntry, Snippet } from "../types";
import { Dialog, EmptyState } from "./NativeControls";
import { importDictionaryCsv } from "./dictionaryCsv";
import { useCollectionActivity, useCollectionPage } from "./CollectionPage";

const searchKey = (value: string) => value.trim().normalize("NFC").toLocaleLowerCase();

type Change<T> =
  | { op: "append"; entries: T[] }
  | { op: "replace"; entry: T }
  | { op: "remove"; ids: string[] };

export type VocabularyEdit =
  | { collection: "dictionary"; change: Change<DictionaryEntry> }
  | { collection: "snippets"; change: Change<Snippet> };

export type VocabularyReply =
  | { status: "saved"; previous_version: string; version: string; count: number }
  | { status: "changed"; version: string; dictionary: DictionaryEntry[]; snippets: Snippet[] };

export function applyChange<T extends { id: string }>(rows: T[], change: Change<T>) {
  if (change.op === "append") return rows.concat(change.entries);
  if (change.op === "replace") return rows.map(row => row.id === change.entry.id ? change.entry : row);
  const removed = new Set(change.ids);
  return rows.filter(row => !removed.has(row.id));
}

interface Props {
  onActivity: (active: boolean) => void;
  kind: "dictionary" | "snippets"; dictionary: DictionaryEntry[]; snippets: Snippet[]; busy: boolean;
  version?: string;
  onEdit: (edit: VocabularyEdit) => Promise<void>;
}
export function VocabularyPage(props: Props) {
  const dictionary = props.kind === "dictionary";
  const latestProps = useRef(props);
  latestProps.current = props;
  const mounted = useRef(false);
  useLayoutEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  const [search, setSearch] = useState("");
  const [editor, setEditor] = useState<{ id: string; term: string; details: string; version?: string; isNew: boolean } | null>(null);
  const stale = !!editor && editor.version !== props.version;
  const [importOpen, setImportOpen] = useState(false);
  const [importHasHeader, setImportHasHeader] = useState(false);
  const [importError, setImportError] = useState("");
  const [importResult, setImportResult] = useState("");
  const [selected, setSelected] = useState(() => new Set<string>());
  const [confirming, setConfirming] = useState(false);
  const [saving, setSaving] = useState(false);
  useLayoutEffect(() => {
    // An external change can reuse an ID. Never reapply an earlier selection.
    setSelected(previous => previous.size ? new Set() : previous);
    setConfirming(false);
  }, [props.version]);
  useCollectionActivity(!!editor || confirming || importOpen || saving, props.onActivity);
  const savingRef = useRef(false);
  const [error, setError] = useState("");
  const entries = useMemo(() => dictionary
    ? props.dictionary.map(e => ({ id: e.id, term: e.term, details: e.aliases.join("、") }))
    : props.snippets.map(e => ({ id: e.id, term: e.trigger, details: e.content })),
  [dictionary, props.dictionary, props.snippets]);
  const latest = stale && !editor?.isNew ? entries.find(e => e.id === editor?.id) : undefined;
  const query = searchKey(search);
  const matches = useMemo(() => query
    ? entries.filter(e => searchKey(`${e.term} ${e.details}`).includes(query))
    : entries, [entries, query]);
  const { rows, controls, resetPage } = useCollectionPage(matches, 60);
  const updateSearch = (value: string) => {
    setSearch(value);
    resetPage();
    setSelected(new Set());
  };
  const toggleEntry = (id: string, checked: boolean) => {
    setSelected(previous => {
      const next = new Set(previous);
      if (checked) next.add(id);
      else next.delete(id);
      return next;
    });
  };
  const locked = props.busy || saving;
  const run = async (action: () => Promise<void>) => {
    if (props.busy || savingRef.current) return;
    savingRef.current = true; setSaving(true); setError("");
    try { await action(); } catch (error) { setError(error instanceof Error ? error.message : String(error)); } finally { savingRef.current = false; setSaving(false); }
  };
  const remove = (ids: ReadonlySet<string>) => run(async () => {
    if (!ids.size) return;
    const change = { op: "remove" as const, ids: [...ids] };
    await props.onEdit(dictionary ? { collection: "dictionary", change } : { collection: "snippets", change });
  });
  const save = () => stale ? undefined : run(async () => {
    if (!editor?.term.trim()) return;
    const key = searchKey(editor.term);
    if (entries.some(e => e.id !== editor.id && searchKey(e.term) === key)) throw new Error(dictionary ? "此詞彙已存在。" : "此觸發短語已存在。");
    if (dictionary) {
      // Editing the canonical spelling must not split a previously saved alias.
      const original = props.dictionary.find(e => e.id === editor.id);
      const aliases = original && original.aliases.join("、") === editor.details ? original.aliases
        : [...new Set(editor.details.split(/[、,，\n]/).map(s => s.trim()).filter(Boolean))];
      const entry = { id: editor.id, term: editor.term.trim(), aliases };
      await props.onEdit({ collection: "dictionary", change: editor.isNew
        ? { op: "append", entries: [entry] } : { op: "replace", entry } });
    } else {
      if (!editor.details.trim()) throw new Error("請填寫展開文字。");
      const original = props.snippets.find(e => e.id === editor.id);
      const content = original?.content === editor.details ? original.content : editor.details.trim();
      const entry = { id: editor.id, trigger: editor.term.trim(), content };
      await props.onEdit({ collection: "snippets", change: editor.isNew
        ? { op: "append", entries: [entry] } : { op: "replace", entry } });
    }
    setSelected(new Set());
    setEditor(null);
  });
  const importFile = async (file: File, skipHeader: boolean) => {
    if (latestProps.current.busy || savingRef.current) { setImportError("詞庫正在更新，請稍後再試。"); return; }
    savingRef.current = true; setSaving(true); setImportError(""); setImportResult("");
    let writeAttempted = false;
    try {
      if (file.size > 5 * 1024 * 1024) throw new Error("CSV 不能大於 5 MB。");
      const bytes = await file.arrayBuffer();
      if (!mounted.current) return;
      let text: string;
      try { text = new TextDecoder("utf-8", { fatal: true }).decode(bytes); }
      catch { throw new Error("檔案不是有效的 UTF-8 編碼。"); }
      const current = latestProps.current;
      if (current.busy || current.kind !== "dictionary") throw new Error("詞庫正在更新或頁面已切換，請稍後再試。");
      const merged = importDictionaryCsv(text, skipHeader, current.dictionary, () => crypto.randomUUID());
      if (merged.added) {
        writeAttempted = true;
        await current.onEdit({ collection: "dictionary", change: {
          op: "append", entries: merged.entries,
        } });
      }
      const details = [`已新增 ${merged.added} 個詞彙`, `略過 ${merged.skippedExisting} 個已存在詞彙`, `略過 ${merged.skippedRepeated} 個檔案內重複詞彙`, `略過 ${merged.emptyRows} 個空白列`];
      if (merged.headerSkipped) details.push("已依選項略過標題列");
      setImportResult(`${details.join("；")}。`);
      setImportOpen(false);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      setImportError(`${writeAttempted ? "儲存時發生問題，請先檢查詞庫再重試。" : "未匯入任何詞彙。"}${message}`);
    } finally {
      savingRef.current = false; setSaving(false);
    }
  };
  return <>
    <header className="page-heading"><h1>{dictionary ? "詞庫" : "常用短語"}</h1><div style={{ display: "flex", gap: 8, flexWrap: "wrap", justifyContent: "flex-end" }}>{dictionary && <button type="button" className="button" disabled={locked} onClick={() => { setError(""); setImportError(""); setImportResult(""); setImportHasHeader(false); setImportOpen(true); }}><FileUp size={16} />匯入 CSV</button>}<button className="button primary" disabled={locked} onClick={() => { setError(""); setEditor({ id: crypto.randomUUID(), term: "", details: "", isNew: true, version: props.version }); }}><Plus size={16} />{dictionary ? "新增詞彙" : "新增短語"}</button></div></header>
    <p className="page-intro">{dictionary ? "辨識後自動更正別名。AI 處理可能會傳送詞庫中的詞彙作拼寫參考。" : "說出完整觸發短語，便會展開為你儲存的文字。只比對完整一句。"}</p>
    <div className="collection-toolbar"><div className="collection-count">全部 <span>{entries.length}</span></div><label className="search-field"><Search size={16} /><input aria-label={dictionary ? "搜尋詞庫" : "搜尋短語"} placeholder={dictionary ? "搜尋詞彙或別名" : "搜尋短語"} value={search} onChange={e => updateSearch(e.target.value)} /></label></div>
    {matches.length > 0 && <div className="selection-toolbar">
      <label><input type="checkbox" disabled={locked} aria-label={query ? "選取全部搜尋結果" : "選取全部項目"}
        checked={selected.size === matches.length}
        onChange={e => setSelected(e.target.checked ? new Set(matches.map(item => item.id)) : new Set())} />
        {query ? "選取全部搜尋結果" : "選取全部"}（{matches.length}）
      </label>
      {selected.size > 0 && <button className="text-button danger" disabled={locked}
        onClick={() => { setError(""); setConfirming(true); }}>刪除已選 {selected.size} 項</button>}
    </div>}
    {controls}
    {confirming && <Dialog title="刪除已選項目" onClose={() => setConfirming(false)} busy={saving}>
      <div className="editor-form">
        <h2>刪除已選 {selected.size} 項？</h2>
        <p>將從此 Mac 移除已選的{dictionary ? "詞彙和別名" : "常用短語"}。此操作無法復原。</p>
        {error && <p className="inline-error" role="alert">{error}</p>}
        <footer>
          <button type="button" className="button" disabled={saving} onClick={() => setConfirming(false)}>取消</button>
          <button type="button" className="button destructive" disabled={locked} onClick={() => void remove(selected)}>確認刪除</button>
        </footer>
      </div>
    </Dialog>}
    {error && !editor && !confirming && <p className="inline-error" role="alert">{error}</p>}
    {dictionary && importResult && <p className="hint" role="status">{importResult}</p>}
    {!matches.length ? <EmptyState icon={dictionary ? <BookOpen /> : <TextQuote />} title={search ? "沒有符合的項目" : dictionary ? "用你習慣的名字" : "常說的話，一句完成"} description={search ? "試試其他關鍵字。" : dictionary ? "加入專有名詞及常見辨識別名。" : "例如將「我的聯絡資料」展開為完整聯絡方式。"} /> : <div className={dictionary ? "dictionary-grid" : "snippet-list"}>{rows.map(entry => <article key={entry.id} className="vocabulary-item"><input type="checkbox" aria-label={`選取 ${entry.term}`} disabled={locked} checked={selected.has(entry.id)} onChange={e => toggleEntry(entry.id, e.target.checked)} /><button className="vocabulary-content" disabled={locked} onClick={() => { setError(""); setEditor({ ...entry, isNew: false, version: props.version }); }}><span>{entry.term}</span>{entry.details && <small>{entry.details}</small>}</button><div className="row-actions"><button className="icon-button" disabled={locked} aria-label={`編輯 ${entry.term}`} onClick={() => { setError(""); setEditor({ ...entry, isNew: false, version: props.version }); }}><Pencil size={14} /></button><button className="icon-button danger" disabled={locked} aria-label={`刪除 ${entry.term}`} onClick={() => void remove(new Set([entry.id]))}><Trash2 size={14} /></button></div></article>)}</div>}
    {editor && <Dialog title={dictionary ? "編輯詞彙" : "編輯短語"} onClose={() => setEditor(null)} busy={saving}>
      <form className="editor-form" onSubmit={e => { e.preventDefault(); void save(); }}>
        <h2>{dictionary ? "詞彙" : "常用短語"}</h2>
        <label className="field">{dictionary ? "正確寫法" : "完整觸發短語"}
          <input autoFocus value={editor.term} readOnly={saving || stale}
            onChange={e => setEditor({ ...editor, term: e.target.value })} required />
        </label>
        <label className="field">{dictionary ? "辨識別名" : "展開文字"}
          <textarea rows={dictionary ? 3 : 6} value={editor.details} readOnly={saving || stale}
            onChange={e => setEditor({ ...editor, details: e.target.value })}
            placeholder={dictionary ? "以逗號或換行分隔" : "輸入完整文字"} required={!dictionary} />
        </label>
        {dictionary && !stale && <p className="hint">保留詞彙本身，將上方別名替換成正確寫法。</p>}
        {error && <p className="inline-error" role="alert">{error}</p>}
        {stale && <>
          {latest ? <div className="vocabulary-latest"><strong>最新內容</strong><p>{latest.term}</p>
            {latest.details && <p>{latest.details}</p>}</div>
            : !editor.isNew && <p className="hint">這個項目已移除。</p>}
          <p className="hint">請先複製需要保留的草稿，再關閉視窗。</p>
        </>}
        <footer>
          <button type="button" className="button" disabled={saving} onClick={() => setEditor(null)}>取消</button>
          <button className="button primary" disabled={locked || stale || !editor.term.trim() || (!dictionary && !editor.details.trim())}>
            {saving ? "儲存中…" : "儲存"}
          </button>
        </footer>
      </form>
    </Dialog>}
    {dictionary && importOpen && <Dialog title="匯入詞彙" onClose={() => setImportOpen(false)} busy={saving}><div className="editor-form"><h2>匯入詞彙</h2><p className="hint">選擇 UTF-8 CSV（最多 5 MB），每行一個詞彙；含逗號的詞彙請用雙引號包住。現有詞彙及別名不會被覆蓋。</p><label><input type="checkbox" checked={importHasHeader} disabled={locked} onChange={e => setImportHasHeader(e.target.checked)} /> 首個非空列是標題，不匯入</label><label className="field">選擇 CSV 檔案<input type="file" accept=".csv,text/csv" disabled={locked} onChange={e => { const file = e.currentTarget.files?.[0]; e.currentTarget.value = ""; if (file) void importFile(file, importHasHeader); }} /></label>{saving && <p className="hint" role="status">匯入中…</p>}{importError && <p className="inline-error" role="alert">{importError}</p>}<footer><button type="button" className="button" disabled={saving} onClick={() => setImportOpen(false)}>取消</button></footer></div></Dialog>}
  </>;
}
