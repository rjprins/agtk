import assert from 'node:assert/strict';
import test from 'node:test';

import { previewChanges } from './preview-changes.js';

function change(originalStart, originalEnd, modifiedStart, modifiedEnd) {
  return {
    originalStartLineNumber: originalStart,
    originalEndLineNumber: originalEnd,
    modifiedStartLineNumber: modifiedStart,
    modifiedEndLineNumber: modifiedEnd,
  };
}

function lines(...text) {
  return (line) => text[line - 1] ?? '';
}

// # Title (1), paragraph (3-4), list (6-7) with items 6 and 7, paragraph (9).
const blocks = [
  { start: 1, end: 1 },
  { start: 3, end: 4 },
  { start: 6, end: 7 },
  { start: 6, end: 6 },
  { start: 7, end: 7 },
  { start: 9, end: 9 },
];
const modified = lines(
  '# Title', '', 'Some text that was', 'edited a little', '', '- one', '- two', '', 'The end.',
);

test('marks the innermost block of a line that replaces a similar one', () => {
  const original = lines('# Title', '', 'Some text that was', 'edited a bit', '', '- one', '- too', '', 'The end.');
  const { changed, deletions } = previewChanges(
    blocks,
    [change(4, 4, 4, 4), change(7, 7, 7, 7)],
    original,
    modified,
  );
  assert.deepEqual([...changed], [[1, 'modified'], [4, 'added']]);
  // "- too" shares no word with "- two": the new item is added, the old one removed.
  assert.deepEqual(deletions, [{ before: 4, lines: [7] }]);
});

test('marks inserted lines as added', () => {
  const original = lines('# Title', '', 'Some text that was', 'edited a little', '', '- one', '');
  const { changed, deletions } = previewChanges(
    blocks,
    [change(6, 0, 7, 7), change(7, 0, 9, 9)],
    original,
    modified,
  );
  assert.deepEqual([...changed], [[4, 'added'], [5, 'added']]);
  assert.deepEqual(deletions, []);
});

test('pairs lines across changes that only blank lines separate', () => {
  // Monaco reports the edited paragraph as inserted and pairs its old text with the new one.
  const { changed, deletions } = previewChanges(
    [{ start: 1, end: 1 }, { start: 3, end: 3 }],
    [change(0, 0, 1, 2), change(1, 1, 3, 3)],
    lines('The old paragraph will be edited.'),
    lines('The old paragraph was edited.', '', 'Brand new text here.'),
  );
  assert.deepEqual([...changed], [[0, 'modified'], [1, 'added']]);
  assert.deepEqual(deletions, []);
});

test('places removed lines before the next block, or at the end', () => {
  const original = lines('Intro', '', '# Title', '', 'x', 'y', '', '- one', '- two', '', 'The end.', '', 'Tail');
  const { changed, deletions } = previewChanges(
    blocks,
    [change(1, 2, 0, 0), change(5, 6, 2, 0), change(12, 13, 9, 0)],
    original,
    lines('# Title', '', '- one', '- two', '', 'The end.'),
  );
  assert.equal(changed.size, 0);
  assert.deepEqual(deletions, [
    { before: 0, lines: [1] },
    { before: 1, lines: [5, 6] },
    { before: null, lines: [13] },
  ]);
});
