// Which rendered Markdown blocks a diff touches.
//
// `blocks` are the preview's blocks in document order, each `{ start, end }`:
// the first and last source line it covers, counting from 1. Nested blocks
// come after the block that contains them. `lineChanges` are Monaco's line
// changes between the original and the shown (modified) text, and
// `originalLine` and `modifiedLine` give a line's text by number.
//
// Returns `changed`, a map from block index to 'added' or 'modified' that
// names only the innermost block holding each changed line, and `deletions`:
// removed lines that no new line replaced, with the index of the block they
// sat before (null at the end of the document).
export function previewChanges(blocks, lineChanges, originalLine, modifiedLine) {
  const changed = new Map();
  const deletions = [];
  for (const region of changeRegions(lineChanges, modifiedLine)) {
    const removed = region.removed.filter((line) => originalLine(line).trim() !== '');
    const removedWords = removed.map((line) => words(originalLine(line)));
    const replaced = new Set();
    for (const line of region.added) {
      const text = modifiedLine(line);
      if (text.trim() === '') continue;
      const lineWords = words(text);
      let kind = 'added';
      removedWords.forEach((other, index) => {
        if (!similar(lineWords, other)) return;
        kind = 'modified';
        replaced.add(index);
      });
      const block = innermostBlock(blocks, line);
      if (block >= 0 && changed.get(block) !== 'modified') changed.set(block, kind);
    }
    const lost = removed.filter((_, index) => !replaced.has(index));
    if (lost.length > 0) {
      const before = blocks.findIndex((block) => block.start > region.after);
      deletions.push({ before: before < 0 ? null : before, lines: lost });
    }
  }
  return { changed, deletions };
}

// Monaco's line changes, with those apart only by blank lines joined into one
// region: Monaco splits an edited stretch of text at arbitrary places. Each
// region lists its added and removed line numbers and the last unchanged
// modified line before it.
function changeRegions(lineChanges, modifiedLine) {
  const regions = [];
  let region = null;
  let next = 0;
  for (const change of lineChanges) {
    const insertion = change.originalEndLineNumber === 0;
    const removal = change.modifiedEndLineNumber === 0;
    // The first modified line at or after the change, and the first after it.
    const start = removal ? change.modifiedStartLineNumber + 1 : change.modifiedStartLineNumber;
    const end = removal ? start : change.modifiedEndLineNumber + 1;
    if (!region || !allBlank(next, start, modifiedLine)) {
      region = { after: start - 1, added: [], removed: [] };
      regions.push(region);
    }
    if (!removal) {
      for (let line = start; line < end; line += 1) region.added.push(line);
    }
    if (!insertion) {
      for (let line = change.originalStartLineNumber; line <= change.originalEndLineNumber; line += 1) {
        region.removed.push(line);
      }
    }
    next = end;
  }
  return regions;
}

function allBlank(from, to, lineText) {
  for (let line = from; line < to; line += 1) {
    if (lineText(line).trim() !== '') return false;
  }
  return true;
}

function words(text) {
  return text.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];
}

// Whether two lines share at least half their words, counting repeats.
function similar(left, right) {
  if (left.length === 0 || right.length === 0) return false;
  const counts = new Map();
  for (const word of right) counts.set(word, (counts.get(word) ?? 0) + 1);
  let shared = 0;
  for (const word of left) {
    const count = counts.get(word) ?? 0;
    if (count === 0) continue;
    counts.set(word, count - 1);
    shared += 1;
  }
  return (2 * shared) / (left.length + right.length) >= 0.5;
}

// The deepest block holding `line`: of the blocks that hold it, the last in
// document order, since a nested block follows the blocks around it.
function innermostBlock(blocks, line) {
  for (let index = blocks.length - 1; index >= 0; index -= 1) {
    const { start, end } = blocks[index];
    if (start <= line && line <= end) return index;
  }
  return -1;
}
