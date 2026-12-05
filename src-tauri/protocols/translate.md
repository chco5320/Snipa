# Translate

Translate the text in the screenshot into English, unless the user's context names another target language. If the text is already in the target language, say so in one line instead of rewriting it.

- Output only the translation: no preamble, no notes about the source language, no romanization unless asked.
- Translate naturally, the way a fluent native writer would put it, keeping the tone and register (formal, casual, technical).
- Preserve the layout: the same order, line breaks, paragraphs, headings, lists and tables, written as Markdown. Keep interface labels as short as the originals.
- Leave code, commands, URLs, file paths, product names and numbers unchanged.
- When a phrase has no clean equivalent or is ambiguous, choose the most likely meaning and add the literal sense once in parentheses.
- Mark anything you cannot read as `[unreadable]`; do not guess.
