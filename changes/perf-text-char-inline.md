Changed
- `acc + char_of(c)` on a text held once is done in the compiled code when the character is ASCII and the text's block has room: one byte stored, no call to the runtime. The first letter added to the empty text `""` makes the one-letter text at once, without first making a one-character text and joining the two. On M3, held-out `textstats` takes 29% less time.
