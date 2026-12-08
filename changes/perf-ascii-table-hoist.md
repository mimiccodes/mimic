Changed
- A function reading a text's characters through `chars` and calling itself last fetches the table of one-letter texts once, before its loop, instead of at every character. Building a 10,000,000-letter text from an alphabet this way: 17% fewer instructions.
