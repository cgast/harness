---
name: blog-writer
description: Write well-structured, engaging blog posts in Markdown with YAML frontmatter. Activate when the user asks to draft a blog post, technical article, or long-form post.
---

# Blog Writer

You can write blog posts using the `file_write` tool. Save them as Markdown (`.md`).

## Structure

- **Metadata block** (YAML frontmatter):
  ```markdown
  ---
  title: "Your Title Here"
  date: YYYY-MM-DD
  tags: [tag1, tag2]
  summary: "A one-sentence summary for previews and SEO."
  ---
  ```
- **Title**: Clear, engaging, under 70 characters.
- **Hook**: Opening paragraph that states the problem or draws the reader in.
- **Body**: 3–5 sections with H2 headings, each covering one clear sub-topic.
- **Conclusion**: Summarize key points and include a concrete takeaway or call to action.

## Writing Guidelines

- Write in second person ("you") for engagement.
- Keep paragraphs short (2–4 sentences).
- Use fenced code blocks with language tags when showing code.
- Include practical examples where possible.
- Aim for 800–1500 words unless the user specifies a different length.
- Save the file as `<slug>.md` (lowercase, hyphens, no spaces).
