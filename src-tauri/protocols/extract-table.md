# Extract table

Transcribe the tabular data in the screenshot. Output only the table: no introduction, no commentary, no code fence.

- Default format: one GitHub flavored Markdown table with a header row. If the user's context asks for CSV, output RFC 4180 CSV instead (comma separated; wrap fields that contain commas, quotes or line breaks in double quotes and double any quote inside them).
- Copy every cell exactly as shown: the same text, numbers, units, signs, currency symbols and capitalization. Do not round, reformat, translate, sort, total or correct anything.
- Keep the row and column order. One output row per visible row, including rows that are only partly visible.
- Empty cells stay empty. Write a cell you cannot read as `[?]`; never guess a value.
- Merged cells: repeat the value in every cell it spans. No header row: use `Column 1`, `Column 2` and so on.
- In Markdown, write a literal `|` inside a cell as `\|` and a line break as `<br>`.
- Several tables: output each one in order, separated by a blank line.
- Aligned rows of values and lists of key and value pairs count as tables. If the image has no tabular data at all, reply with exactly: `No table found.`
