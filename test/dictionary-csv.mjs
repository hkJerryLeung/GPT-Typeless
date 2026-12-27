import assert from "node:assert/strict";
import test from "node:test";
import { importDictionaryCsv, mergeDictionaryTerms, parseDictionaryCsv } from "../src/components/dictionaryCsv.ts";

test("parses UTF-8 BOM, quoted commas, escaped quotes, newlines and explicit headers", () => {
  const parsed = parseDictionaryCsv('\uFEFF\r\n詞彙\r\n"Acme, Inc."\r\n"Say ""hello"""\r\n"two\nlines"\r\n', true);
  assert.deepEqual(parsed, { terms: ["Acme, Inc.", 'Say "hello"', "two\nlines"], emptyRows: 1, headerSkipped: true });
  assert.deepEqual(parseDictionaryCsv("word\nAlice\n").terms, ["word", "Alice"]);
});

test("rejects malformed or ambiguous CSV before any merge", () => {
  for (const input of ['"unfinished', 'bad"quote', '"closed"oops', "one,two", 'valid\n"still,bad",extra', "bad\0value"]) {
    assert.throws(() => parseDictionaryCsv(input), Error, input);
  }
  assert.throws(() => parseDictionaryCsv(" \n\n"), /沒有可匯入/);
  assert.throws(() => parseDictionaryCsv("header\n", true), /標題之後沒有/);
  assert.throws(() => parseDictionaryCsv("ok\nother,extra"), /第 2 行/);
});

test("merges only new terms and preserves existing entries, aliases, and IDs", () => {
  const existing = [
    { id: "old", term: "WWT", aliases: ["double-u"] },
    { id: "accent", term: "Café", aliases: ["cafe"] },
  ];
  const original = structuredClone(existing);
  const ids = ["old", "new-1", "new-2"];
  const parsed = parseDictionaryCsv('wwt\nCAFE\u0301\nNew phrase\nnew PHRASE\n"Acme, Inc."\n');
  const merged = mergeDictionaryTerms(existing, parsed.terms, () => ids.shift());
  assert.equal(merged.added, 2);
  assert.equal(merged.skippedExisting, 2);
  assert.equal(merged.skippedRepeated, 1);
  assert.deepEqual(existing, original);
  assert.strictEqual(merged.entries[0], existing[0]);
  assert.strictEqual(merged.entries[1], existing[1]);
  assert.deepEqual(merged.entries.slice(2), [
    { id: "new-1", term: "New phrase", aliases: [] },
    { id: "new-2", term: "Acme, Inc.", aliases: [] },
  ]);
  const repeated = mergeDictionaryTerms(merged.entries, parsed.terms, () => { throw new Error("should not allocate IDs"); });
  assert.equal(repeated.added, 0);
  assert.equal(repeated.skippedExisting, 5);
  assert.deepEqual(repeated.entries, merged.entries);
});

test("refuses an ID collision without modifying existing entries", () => {
  const existing = [{ id: "same", term: "existing", aliases: ["kept"] }];
  assert.throws(() => mergeDictionaryTerms(existing, ["new"], () => "same"), /識別碼/);
  assert.deepEqual(existing, [{ id: "same", term: "existing", aliases: ["kept"] }]);
});

test("streaming CSV adds only distinct new terms and validates the entire file before minting IDs", () => {
  const existing = [{ id: "one", term: "Café", aliases: ["Acme, Inc."] }];
  const before = structuredClone(existing);
  let calls = 0;
  const makeId = () => "item-" + ++calls;
  assert.throws(() => importDictionaryCsv("start\nnext\r\n\"bad", false, existing, makeId), /第 3 行/);
  assert.equal(calls, 0);
  const csv = '\uFEFF\n標題\r\nCAFE\u0301\r\n"WWT, Inc."\r\n"WWT, inc."\r\n"First\r\nSecond"\n""\r\n';
  const result = importDictionaryCsv(csv, true, existing, makeId);
  assert.equal(calls, 2);
  assert.deepEqual(result, {
    entries: [
      {id:"item-1",term:"WWT, Inc.",aliases:[]},
      {id:"item-2",term:"First\r\nSecond",aliases:[]}
    ],
    added: 2, skippedExisting: 1, skippedRepeated: 1, emptyRows: 2, headerSkipped: true,
  });
  assert.deepEqual(existing, before);
});

test("large repeated, quoted and malformed records retain the same row semantics", () => {
  const repeated = '"x""y"\n'.repeat(80000);
  let ids = 0;
  const result = importDictionaryCsv(repeated, false, [], () => String(++ids));
  assert.equal(result.entries[0].term, 'x"y'); assert.equal(ids, 1);
  assert.equal(result.skippedRepeated, 79999);
  const phrase = 'Some text 🐦 '.repeat(20000);
  assert.equal(parseDictionaryCsv('"' + phrase + '"').terms[0], phrase.trim());
  assert.throws(() => parseDictionaryCsv('"line1\r\nline2"\r\nbad' + ",".repeat(500000)), /第 3 行有多於一欄/);
  for (const input of ['"bad" ', '"a"\t', '""x', '"""', 'x\n,', 'x,\n', '"a",', 'x\r\nfoo\u001f']) {
    assert.throws(() => parseDictionaryCsv(input), Error, input);
  }
  assert.deepEqual(parseDictionaryCsv('\\n\r\n""""\n"a,b,c"\r字\t詞\r').terms, ['\\n', '"', 'a,b,c', '字\t詞']);
});

test("import never changes original rows or allocates IDs when all terms already exist", () => {
  const existing = [{id: "a",term:"alpha",aliases:["A,L"]}];
  const result = importDictionaryCsv('ALPHA\naLPHA\n', false, existing, () => { throw Error("unexpected allocation"); });
  assert.deepEqual(result.entries, []);
  assert.equal(result.skippedExisting, 2); assert.equal(result.added, 0);
  assert.throws(() => importDictionaryCsv("beta\n", false, existing, () => "a"), /識別碼/);
  assert.deepEqual(existing, [{id:"a",term:"alpha",aliases:["A,L"]}]);
});
