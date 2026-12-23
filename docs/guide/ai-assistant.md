# AI Shell Assistance (`yo`)

With shell integration enabled, type `yo <task or question>` in zsh, bash, fish, or nushell. The assistant can suggest a command in your editable prompt, answer inline, or inspect recent terminal output. Commands run when you press Enter. Ctrl+C cancels thinking; typing, paste, and Enter during thinking wait in a per-pane queue until the response and prompt are ready. An Enter queued during thinking can run the suggestion once it appears.

For example, add this to `~/.litty/config` and set `OPENAI_API_KEY` in Litty's environment:

```ini
ai-provider = openai
ai-model = gpt-5.2
ai-thinking = off
ai-web-search = false
```

Providers are `anthropic`, `openai`, `openrouter`, `deepseek`, `kimi`, `qwen`, `zai`, and `ollama`. OpenAI uses Responses by default; a full `ai-base-url` ending in `/chat/completions` selects Chat Completions. For Ollama, use `ai-provider = ollama` and `ai-model = <your installed model>`; no key is required. `ai-base-url` accepts an API root such as `http://localhost:11434/v1` or a complete endpoint. Custom models can set `ai-context-window` in tokens.

Keys resolve from `ai-api-key`, the selected provider's environment variable (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `KIMI_API_KEY`, `QWEN_API_KEY`, or `ZAI_API_KEY`), Yosh `~/.yoconf`, or the matching `~/.<provider>key` file. Explicit Litty provider/model/endpoint settings override Yosh fallback values. Configuration is read when a query starts. Thinking and web search are off by default; server web search is available through Anthropic and Responses endpoints.

Multi-step suggestions still require Enter for every command. Editing a pending suggestion continues the workflow with the command actually executed and its output. Empty Enter, Ctrl+C, or a new `yo` query cancels the previous chain. Model-requested scrollback and continuation output are sent to the configured provider; sessions and the last response stay in memory per pane. Local commands are `yo reset`, `yo show last response`, and `yo show documentation`.

## Trigger word

`ai-trigger` sets the word that starts a query (default `yo`). It must be one shell word of letters, digits, `_` and `-` (at most 32 characters, not starting with a digit or `-`); `ai-trigger = off` turns AI invocation off, and an empty value restores the default. The Rust side matches it live; the shell scripts read it once when a shell starts, so open a new tab or split after changing it. With another trigger or none, `yo` is an ordinary command again (for example Yeoman's `yo generator` runs the real executable). Nushell cannot define a command under a chosen name, so a renamed trigger there works only by Litty's own Enter interception, and its `yo` function forwards to the real `yo`.

## Redaction before sending

Everything sent to the provider (queries, continuation output, scrollback the model requests, recorded executed commands and compaction requests) is first filtered. Matches are replaced with `[REDACTED:kind]` and the status line says how many were removed.

Covered:

- **Keys and tokens:** PEM private key blocks (a truncated block is cut to the end; in terminal output, an end line without a start line before it also removes everything back to the previous key or the start of the output), AWS access key ids, GitHub tokens and `Bearer` tokens. After the word `bearer`, also on the next line, a word of eight or more characters is taken for the token; when a `:` or a spaced `=` follows it, as in `access_token: ...`, the value after that is replaced too.
- **The other half of a key pair:** text joined to an AWS key id or a GitHub token by `:` or `=` without a space (`AKIA...:secret`, and in a URL up to the `@`), except numbers of up to five digits such as ports and line numbers, and paths that start with `/`, `./`, `../` or `~/`; and a string with the shape of an AWS secret access key that follows after spaces, quotes, `:`, `=`, `,` or `|`.
- **Named values** of at least four characters, when the name contains password, passwd, secret, token, `api_key` or `access_key` (also written with `-`, or as one word) and is followed by `=` or `:`. An unquoted value ends at the first space, but `\ `, `$(...)` and a string inside it (`abcd"..."`, `{db:"..."`) belong to it. A quote that is never closed hides the rest of the line, unless a stray quote of the same kind stands before it on that line.
- **Lists and blocks:** the quoted strings of a list (`tokens: ["...", "..."]`), and the indented lines after `name: |` or `name: >` in YAML, when the name is the first thing on its line.
- **`:=` and `=>`:** quoted values, and unquoted ones that look generated: eight or more characters with a letter and a digit, and no bracket or `$`.
- **Quoted names**, as in JSON (`"api_key": "..."`, also with the quotes escaped inside a shell string), that consist of letters, digits, `_`, `.` or `-`: quoted values, and unquoted ones that look generated.
- **AWS CLI:** the answer to `AWS Secret Access Key [None]:` and the value in `aws configure set aws_secret_access_key ...`.

Not covered, among others:

- other secret shapes, short values, and values passed as `--flag value`
- a piece from the middle of a private key, with neither its first nor its last line, and a key without its first line in a typed or recorded command
- quoted names with other characters (`"vault/password"`), and their values without quotes when these are only letters or only digits
- a string after a space inside an unquoted value: in `{secrets: {db: "..."}}` only `{db:` is replaced
- strings in a call or an index (`token = decode("...")`), and unquoted list items after the first
- the later lines of a quoted value that spans several lines
- names with a space, such as `API KEY = ...`
- the second of two strings joined into one value, when both hold a space
- what follows a literal `\n`, `\r` or `\t` in a value that is more than one plain or quoted word after `=` or `:`
- when a long chat is compacted, YAML blocks and lists that span several lines in the arguments of a tool call

More than the secret can go too: in `secret: secretName: my-tls` both `secretName:` and `my-tls` are replaced. This is a bounded safety net, so do not rely on it for sensitive output.

Network errors such as a failed name lookup, a timeout or a dropped connection are retried with backoff (10 attempts in all); when the endpoint cannot be connected to at all (for example nothing listens on that port), `yo` fails at once with curl's own error.

---

Back to the [README](../../README.md).
