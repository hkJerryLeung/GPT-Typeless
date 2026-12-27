export interface DictionaryItem {
  id: string;
  term: string;
  aliases: string[];
}

export interface ParsedDictionaryCsv {
  terms: string[];
  emptyRows: number;
  headerSkipped: boolean;
}

// A record is one field. Slice the original input only at a complete record.
// This avoids a character-by-character string and a potentially huge column array.
function visitCsv(text: string, skipHeader: boolean, visit: (term: string) => void) {
  let emptyRows = 0, headerSkipped = false, found = false;
  let line = 1, recordLine = 1;
  let start = text.startsWith("\uFEFF") ? 1 : 0;
  let quoted = false, closed = false, escaped = false;

  function finish(end: number) {
    if (quoted) throw new Error(`第 ${recordLine} 行的雙引號未關閉。`);
    const field = closed ? text.slice(start + 1, end - 1) : text.slice(start, end);
    const term = (escaped ? field.replace(/""/g, '"') : field).trim();
    if (!term) emptyRows++;
    else if (skipHeader && !headerSkipped) headerSkipped = true;
    else { visit(term); found = true; }
    closed = escaped = false;
  }

  for (let i = start; i < text.length; i++) {
    const char = text[i];
    if (char === "\r" || char === "\n") {
      if (!quoted) finish(i);
      if (char === "\r" && text[i + 1] === "\n") i++;
      line++;
      if (!quoted) { start = i + 1; recordLine = line; }
    } else if (char < " " && char !== "\t") {
      throw new Error(`第 ${line} 行包含不支援的控制字元。`);
    } else if (quoted) {
      if (char !== '"') continue;
      if (text[i + 1] === '"') { escaped = true; i++; }
      else { quoted = false; closed = true; }
    } else if (char === ",") {
      throw new Error(`第 ${recordLine} 行有多於一欄；請每行只放一個詞彙，含逗號的詞彙請用雙引號包住。`);
    } else if (char === '"' && i === start) {
      quoted = true;
    } else if (char === '"' || closed) {
      throw new Error(`第 ${line} 行的雙引號格式不正確。`);
    }
  }
  if (start < text.length) finish(text.length);
  if (!found) throw new Error(skipHeader && headerSkipped ? "標題之後沒有可匯入的詞彙。" : "CSV 沒有可匯入的詞彙。");
  return { emptyRows, headerSkipped };
}

export function parseDictionaryCsv(input: string, skipHeader = false): ParsedDictionaryCsv {
  const terms: string[] = [];
  const summary = visitCsv(input, skipHeader, term => terms.push(term));
  return { terms, ...summary };
}

function additions(existing: readonly DictionaryItem[]) {
  const keyFor = (term: string) => term.trim().normalize("NFC").toLocaleLowerCase();
  const existingTerms = new Set(existing.map(entry => keyFor(entry.term)));
  const unique = new Map<string, string>();
  let skippedExisting = 0, skippedRepeated = 0;
  function visit(term: string) {
    const key = keyFor(term);
    if (existingTerms.has(key)) skippedExisting++;
    else if (unique.has(key)) skippedRepeated++;
    else unique.set(key, term);
  }
  function finish(createId: () => string) {
    const entries: DictionaryItem[] = [];
    if (unique.size) {
      const ids = new Set(existing.map(entry => entry.id));
      for (const term of unique.values()) {
        let id = "";
        for (let attempt = 0; attempt < 10; attempt++) {
          const candidate = createId();
          if (candidate && !ids.has(candidate)) { id = candidate; break; }
        }
        if (!id) throw new Error("未能建立不重複的詞彙識別碼，請重試。");
        ids.add(id);
        entries.push({ id, term, aliases: [] });
      }
    }
    return { entries, added: entries.length, skippedExisting, skippedRepeated };
  }
  return { visit, finish };
}

// The native edit needs only new rows. Allocate IDs after validating every record.
export function importDictionaryCsv(input: string, skipHeader: boolean, existing: readonly DictionaryItem[], createId: () => string) {
  const collector = additions(existing);
  const summary = visitCsv(input, skipHeader, collector.visit);
  return { ...collector.finish(createId), ...summary };
}

export function mergeDictionaryTerms(existing: readonly DictionaryItem[], terms: readonly string[], createId: () => string) {
  const collector = additions(existing);
  terms.forEach(collector.visit);
  const added = collector.finish(createId);
  return { ...added, entries: [...existing, ...added.entries] };
}
