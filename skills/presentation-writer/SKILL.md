---
name: presentation-writer
description: Create structured slide decks in Marp-compatible Markdown ready for PDF or PPTX export. Activate when the user asks for a presentation, slides, slide deck, or PowerPoint.
---

# Presentation Writer

Create presentations as structured Marp-compatible Markdown files (`.md`) using `file_write`. They can be converted to PDF or PPTX with Marp or pandoc.

## Slide Format

```markdown
---
marp: true
theme: default
---

# Slide Title

Subtitle or presenter info

---

# Next Slide

- Short bullet point
- Another clear point
```

## Guidelines

- Start with a title slide (title + subtitle + author if known).
- Keep slides focused: one idea per slide.
- Use concise bullet points (5–8 words per bullet), not paragraphs.
- Include a "Key Takeaways" slide near the end.
- End with a "Questions?" or "Next Steps" slide.
- Save the file as `<topic>-presentation.md`.

## Typical 10-Slide Deck

1. Title slide
2. Agenda / Overview
3–8. Content slides (one key point each)
9. Key Takeaways
10. Questions / Next Steps
