# AI Shell Assistance (`yo`)

With shell integration enabled, type `yo <task or question>` in zsh, bash, fish, or nushell. The assistant can suggest a command in your editable prompt, answer inline, or inspect recent terminal output. Commands run when you press Enter. Where Litty takes a `yo` line over itself (nushell, macOS Bash 3.2, a line that starts with a space or is very long), it throws the typed line away with Ctrl+C (a private key in fish) and never submits it: the line stays on screen and the answer follows at a new prompt. If the editor does not open one, because it waits for another key, nothing runs; Ctrl+C ends the request and is sent to the shell too, to throw the line away. Where Litty would take it over, a `yo` line picked from the history search is put on the input line for you to run with Enter. In vi mode, zsh, Bash and fish are in insert mode once the answer is shown, so that the suggestion is typed as text. Ctrl+C cancels thinking; typing, paste, and Enter during thinking wait in a per-pane queue until the response and prompt are ready. An Enter queued during thinking never runs a suggestion, which you have not seen yet: with a suggestion on the prompt, a queued line and all behind it are discarded, while queued text without an Enter is added to the suggestion, up to the first key that is neither text nor a paste. A queued `yo` line that the shell would run as a command is put on the prompt without its Enter, and what was queued behind it is discarded: press Enter to ask. Where Litty takes `yo` lines over itself, the same applies to the Enter of a queued line that was edited with keys or pasted, because Litty cannot read what is on it. Around an answer Litty waits for the shell to redraw its prompt: before showing it when the pane was just resized, and again after it. Each wait lasts 2 seconds at most; then Litty goes on. If the redraw after the answer does not come, Litty still puts the suggestion on the input line but discards the queued input and says so, because it could run as a different command. Ctrl+C ends such a wait at once and discards that input. If the shell does not pass a `yo` line on within 2 seconds, for example because a menu took the Enter, the request ends with a notice and your keys go to the shell again. While a request still waits for the prompt it starts at, Ctrl+C ends the request and is sent to the shell too.

Litty takes a `yo` line over only at the prompt of the shell it started in the pane. That shell gets a random token at its start, takes it out of its environment, and announces each of its prompts with it; a prompt that is not announced gives no question. Nor does a line that continues a command, in a heredoc or an open quote. In a shell on another machine (over SSH), in a container, or in a shell started from the first one, `yo` is therefore a command like any other, also when that shell marks its prompts. Jumping between prompts and selecting output still work there. In Bash before 4.4, macOS's 3.2 included, `yo` is off when your startup files set a `DEBUG` trap of their own, because nothing then tells Litty when a command starts. In such a Bash a prompt also ends for `yo` once you enter a line there. After you typed lines ahead, sent several at once or answered a program's question, a list of completions ends it too, and so does deleting a line longer than the row (Ctrl+U), until you press Ctrl+C at a prompt or ask a question in macOS's Bash 3.2; the next prompt takes `yo` again. macOS's Bash 3.2 tells you when a `yo` line was not taken: press Ctrl+C, then ask again.

For example, add this to `~/.litty/config` and set `OPENAI_API_KEY` in Litty's environment:

```ini
ai-provider = openai
ai-model = gpt-5.2
ai-thinking = off
ai-web-search = false
```

Providers are `anthropic`, `openai`, `openrouter`, `deepseek`, `kimi`, `qwen`, `zai`, and `ollama`. OpenAI uses Responses by default; a full `ai-base-url` ending in `/chat/completions` selects Chat Completions. For Ollama, use `ai-provider = ollama` and `ai-model = <your installed model>`; no key is required. `ai-base-url` accepts an API root such as `http://localhost:11434/v1` or a complete endpoint. Custom models can set `ai-context-window` in tokens.

Without `ai-model`, Litty uses `claude-sonnet-5-6` (Anthropic), `gpt-5.2` (OpenAI), `anthropic/claude-sonnet-5.6` (OpenRouter), `deepseek-flash` (DeepSeek), `kimi-k3.1-pro` (Kimi), `qwen3.7-plus` (Qwen), `glm-4.7` (Z.ai) and `qwen3` (Ollama). Vendors retire models: if `yo` answers with HTTP 404, set `ai-model` to a name from the vendor's list.

Keys resolve from `ai-api-key`, the selected provider's environment variable (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `KIMI_API_KEY`, `QWEN_API_KEY`, or `ZAI_API_KEY`), Yosh `~/.yoconf`, or the matching `~/.<provider>key` file. A config file with `ai-api-key` is [kept readable by you only](configuration.md). Explicit Litty provider/model/endpoint settings override Yosh fallback values. Configuration is read when a query starts. Thinking and web search are off by default. With `ai-thinking = off` Litty turns thinking off for DeepSeek, Z.ai's GLM-4.6 to GLM-5.2, OpenAI's `gpt-5.2` models, and Qwen's `qwen3.5-plus`, `qwen3.6-plus` and `qwen3.7-plus` models, dated names included. Claude models (5 and later) and Kimi K3 always think, so it asks them for the lowest effort instead. To other models it sends no thinking setting, so one that thinks by default, or cannot turn it off (GLM-5.3 and later), keeps thinking. That includes thinking models in Ollama: if answers are slow, choose one that does not think. Server web search is available through Anthropic and Responses endpoints.

Multi-step suggestions still require Enter for every command. Editing a pending suggestion continues the workflow with the command actually executed and its output. Empty Enter, Ctrl+C, or a new `yo` query cancels the previous chain. After each command of such a workflow the provider gets the command, its exit status and the terminal's text from your question on (the question, the answers, the commands and their output; the last 200 lines at most), nothing from before the question. The model can also ask for recent scrollback, which can reach further back. Both are sent to the configured provider; sessions and the last response stay in memory per pane. Local commands are `yo reset`, `yo show last response`, and `yo show documentation`.

## Trigger word

`ai-trigger` sets the word that starts a query (default `yo`). It must be one shell word of letters, digits, `_` and `-` (at most 32 characters, not starting with a digit or `-`); `ai-trigger = off` turns AI invocation off, and an empty value restores the default. The Rust side matches it live; the shell scripts read it once when a shell starts, so open a new tab or split after changing it. With another trigger or none, `yo` is an ordinary command again (for example Yeoman's `yo generator` runs the real executable). Nushell cannot define a command under a chosen name, so a renamed trigger there works only by Litty's own Enter interception, and its `yo` function forwards to the real `yo`.

## Redaction before sending

The text sent to the provider is first filtered: queries, continuation output, scrollback the model requests, recorded executed commands, the working directory, the model's earlier replies and suggested commands when they are sent again, and compaction requests and their summaries. The reasoning, the web searches with their results, and the citations that a provider returns go back to it as they came, since they can be signed or encrypted. Matches are replaced with `[REDACTED:kind]`. The status line says how many were removed for the current question up to that request; what is removed later, from the final reply, and what a compaction removes is not shown.

You see a reply and its suggested command unfiltered. The model later sees its own command with the marker in place of the secret.

Covered:

- **Keys and tokens:** PEM and PGP private key blocks (a truncated block is cut to the end of its text; in terminal output, an end line without a start line before it also removes everything back to the previous key or the start of the output), AWS access key ids, GitHub tokens and `Bearer` tokens. After the word `bearer`, also on the next line, a word of eight or more characters is taken for the token; when a `:` or a spaced `=` follows it, as in `access_token: ...`, the value after that is replaced too.
- **The other half of a key pair:** text joined to an AWS key id or a GitHub token by `:` or `=` without a space (`AKIA...:secret`, and in a URL up to the `@`), except numbers of up to five digits such as ports and line numbers, and paths that start with `/`, `./`, `../` or `~/`; and a string with the shape of an AWS secret access key that follows after spaces, quotes, `:`, `=`, `,` or `|`, or that stands before the AWS key id in the same way. One name can stand between the two (`<secret> aws_access_key_id=AKIA...`). In a URL, `%3A` counts as `:`, and the text up to the next `&` or line break goes, also an encoded one (`\n`).
- **Named values** of at least four characters, when the name contains password, passwd, passphrase, secret, token, `api_key` or `access_key` (also written with `-`, or as one word) and is followed by `=` or `:`. An unquoted value ends at the first space, but `\ `, `$(...)` and a string inside it (`abcd"..."`, `{db:"..."`) belong to it. A quote that is never closed hides the rest of the line, unless a stray quote of the same kind stands before it on that line. A string in triple quotes can span lines.
- **Names with a space:** `API key`, `access key` and `secret key`: quoted values, and unquoted ones that look generated, except addresses (`https://...` without a user name, `arn:...`).
- **Names with a type** in code (`password: str = "..."`, `const TOKEN: &[u8] = b"..."`): quoted values, and unquoted ones that look generated. Strings also after `password!:` and `password?:` (TypeScript), after a name with a space (`API key: str = "..."`), and behind `(` or `*` (`password: str = (b"...")`).
- **Names in bold, italics or backticks** in Markdown (`**password:** ...`, `**password**: ...`, ``**`password`** = ...``, `` `password`: ... ``, `` `password:` ... ``): values in quotes or backticks, and a single word that holds a digit or stands alone on its line.
- **Lists and blocks:** the quoted strings of a list (`tokens: ["...", "..."]`), and the indented lines after `name: |` or `name: >` in YAML, when the name is the first thing on its line. When a quote stands right before the name (`-p 'token: |`), each line goes that holds no quote inside it and no name with a value of its own, up to the next quote of that kind, which ends the block. What follows it on the line stays.
- **Items on lines of their own:** below `tokens: [`, `tokens = [` or, in a shell, `TOKENS=(`: strings, and words that look generated, if the list is closed and holds nothing else than such items and plain words (see below). This can also take names with digits from code, such as `sha256_hash`.
- **Line continuations:** the first word or string on the line below `--token=\` or `export TOKEN=\`.
- **Literal line breaks:** when the lines are separated by `\n` in a string, as for `printf` or `curl -d`: the lines below `token: |`, and the items below `tokens: [`.
- **Names below a name:** when a line ends in such a name and `:` or `=` (`Secrets:`), the first word on the next line that has text is replaced if it has four or more characters, and if that word is or starts a name (`**API_TOKEN**: ...`, `setenv("token", ...)`), the value of that name too.
- **YAML below a name:** when a line holds only a name that ends in one of these words, also as a plural and in any case, and `:` (`secrets:`, `myApiKeys:`), the values of all indented members below it, whatever their names (`db: ...`), and list items that look generated (`- ...`). Kept are numbers, also when they could be a PIN, quantities (`128Mi`), `true`, `false`, `null`, types, templates and variables (`{{ ... }}`, `${NAME}`), addresses, paths, `!Ref` and `!Sub`, and members that name or describe a secret (`name`, `file`, `environment`, `source`, `target`, `path`, `repository`, `tag`, `type`, `format`, `title`, `description`, `in`, `$ref`, and `key` unless its value looks generated). The name of the first member is still replaced, as below any such name, and its value is only kept if the same value stands behind no other name in the text. A value that looks like a line of a private key becomes `[REDACTED:long-secret]`, so that a compaction still knows it as one.
- **Lists that start with a comment:** the strings on the lines below `tokens: [ # ...` or `tokens = [ // ...`.
- **`:=` and `=>`:** quoted values, and unquoted ones that look generated: eight or more characters with a letter and a digit, and no bracket or `$`.
- **Quoted names**, as in JSON (`"api_key": "..."`, also with the quotes escaped inside a shell string), that consist of letters, digits, `_`, `.` or `-`: quoted values, and unquoted ones that look generated. The name can also be an index (`config['password'] = ...`) or the first argument of `define(`, `setenv(` or `putenv(`.
- **Compaction:** when a long chat is summarized, a private key without its end line is removed to the end of its message, and so is every later message with a line that looks like part of a key (40 or more characters of base64). Such later messages also go after a whole key that was removed.
- **Tokens with a known start**, when the rest looks random: `sk-` (OpenAI, Anthropic), `sk_live_`, `sk_test_`, `rk_live_`, `rk_test_` (Stripe), `xoxb-` and its relatives, `xapp-` (Slack), `glpat-`, `gldt-`, `glrt-` (GitLab), `npm_`, `pypi-`, `AIza` (Google), `hvs.`, `hvb.`, `hvr.` (Vault), and JWTs (`eyJ...`). With their fixed shape, also when it does not look random: `hf_` and 34 or more letters or digits (Hugging Face), and `SG.`, 22 characters, `.` and 43 more (SendGrid).
- **Passwords in a URL** (`https://user:...@host`), up to the last `@`.
- **HTTP headers:** `Basic` credentials; in `Cookie:` everything after the first `name=`, and in `Set-Cookie:` the value of the cookie.
- **Passphrases with spaces:** when the first word of an unquoted passphrase is replaced, the rest of its line goes too, in two forms: `GPG_PASSPHRASE=...` in capitals at the start of a line, also after `export` or `declare -x`, and `passphrase: ...` at the start of a line, also after `- `, up to a comment. In `MY_PASSPHRASE=... ./deploy.sh` this takes the command as well.
- **Names that end in `pass`** behind another word (`DB_PASS`, `dbPass`), except steps and results such as `render_pass` and `TEST_PASS`: any value after a name in capitals with `_`, otherwise values in quotes and ones that look generated.
- **Names that end in `key`:** values that look generated, after names such as `private_key`, `encryption_key` and `SIGNING_KEY`, and if they also look random after other names in capitals with `_` (`STRIPE_KEY`), except names such as `PUBLIC_KEY`, `PRIMARY_KEY` and `CACHE_KEY`.
- **`name:` with `value:`** on the next line or after a comma, as for the variables of a Kubernetes container: the value, when the name is one of those above.
- **Password files:** the password of an entry of `.netrc` (`machine ... login ... password ...`) and of `.pgpass` (`host:port:database:user:...`, with a port of four or five digits or `*`).
- **MySQL and MariaDB clients:** the password joined to `-p` (`mysql -u root -p...`).
- **curl:** the password in `-u user:password`, `--user`, `-U` and `--proxy-user`, also joined (`-uuser:...`, `-su user:...`, `--user=...`) and in quotes. The user name stays, and so do variables (`$TOKEN`) and placeholders.
- **sshpass:** the password of `-p`, but not what `-f`, `-e` or `-P` are given.
- **AWS CLI:** the answer to `AWS Secret Access Key [None]:` and the value in `aws configure set aws_secret_access_key ...`.

Kept, although the name contains one of these words:

- a number of up to 13 digits after the name of an amount or a time (`token_count = 12345`, `max_tokens`, `token_expires_in`)
- `true` and `false` after the name of a yes or no (`automountServiceAccountToken`, `has_password`, `password_required`)
- a line and column after the name of a source file (`src/token.rs:12:5`)
- the name of a common type after `:`, when the name before it is one of an amount or of a yes or no (`token_count: usize`)
- after any name, a common type after `:` when its punctuation shows that it is one (`&'static str`, `Option<String>`, `string;`)

Otherwise, and except in YAML below a name, such values are replaced, since a PIN is a number too. So are the names of Kubernetes secrets (`secretName: my-tls`), which cannot be told from a password.

Not covered, among others:

- other secret shapes, short values, and values passed as `--flag value`, also `curl -b ...` and `wget --password ...`
- with `curl` and `sshpass`: a password of less than four characters, one joined from pieces whose last quote is cut off (`-p abcd"efgh`), the command as a list of strings (`["curl", "-u", ...]`), `curl.exe`, and an option behind a string in quotes of more than 4096 bytes
- `MYSQL_PWD=...` and other names that end in `PWD`
- a token given as the user name of a URL (`https://<token>@host`) if it has no known start, and a password in a URL that holds a space, a quote, `<` or `>`, or that starts with digits and then has `/`, `?` or `#` (`https://user:12/ab@host`), which looks like a port
- `Basic` credentials that are written out before they are encoded (`$(echo -n user:... | base64)`), other schemes than `Basic` and `Bearer`, and cookies outside of these headers
- `value:` that stands before its `name:`, or whose value is a YAML block (`value: |`)
- names that end in `pass` or `key` in Markdown (`**DB_PASS:** ...`), as the first line of a list or a block, or with more behind the word (`DB_PASS_1`), the names `pass` and `key` alone, and after a name that ends in `pass` and is not in capitals with `_` (`db_pass`, `db-pass`) a value without quotes that does not look generated: shorter than eight characters, without a letter or a digit (`db-pass: aHVudGVyMg==`), or with a bracket or `$`
- the words after the first one of an unquoted passphrase in other forms (`wpa_passphrase=two words`), and all of it when its first word has less than four characters
- a password joined to `-p` behind a quote inside the word (`mysql -pab"cd"`), and the command as a list of strings (`["mysql", "-p..."]`)
- entries of `.netrc` in one string with a literal `\n`, and of `.pgpass` with a `\:`, a user with an `@`, a socket directory or a port of up to three digits
- a piece from the middle of a private key, with neither its first nor its last line, and a key without its first line in a typed or recorded command or in a reply
- when a long chat is compacted, a later message that holds only a short last line of a truncated private key
- reasoning that a provider returns as plain text (`reasoning_content`)
- quoted names with other characters (`"vault/password"`), and their values without quotes when these are only letters or only digits
- the value of a name without one of these words or endings, except in YAML below a name that has one, and the cells of a table
- in YAML below such a name: a value that holds a quote, a backtick, a backslash or one of the words above with `=` or `:` (`db: "a\"b"`), several words after a member whose own name has one of these words (`password: my horse`), a value on the line below its member (also after `|` or `>`), the member below a line that ends in one of these words and `:` or `=` (`prompt: Enter password:`), list items of plain words, members that are commented out or whose name holds a space, the strings of a list that starts with a comment if it is the first member, and values such as `*x` and `{{a}}x{{b}}`, which look like an alias or a template
- YAML below a name with an anchor or a tag (`secrets: &default`), and in the output of `diff` (`+secrets:`)
- when a long chat is compacted, the rest of a message after a private key, if its only line that looks like a part of the key was replaced before by another rule than the one for YAML (`token: <60 characters>`): without that line the message is not taken for a part of the key
- a string after a space inside an unquoted value: in `{secrets: {db: "..."}}` only `{db:` is replaced
- a value in a fenced code block below its name, and one that follows a name in bold or backticks without a space (`**password**:...`)
- names in double backticks, in HTML tags (`<b>password</b>: ...`) or in brackets (`[password]: ...`), and names in backticks with more text or a quote before the `:` (`` `password` (string): ... ``, `` "`password`": ... ``)
- names in backticks with other characters behind them inside the backticks (`` `${API_TOKEN}`: ... ``, `` `API_TOKEN=`: ... ``, `` `token[0]`: ... ``), or with `:=`, `=>`, a dash or a word instead of the `:`
- after a name in bold or backticks, a value in double backticks, and one of several words in bold (``**`...`**``)
- after a name in backticks with the `:` behind them, a value without quotes that holds one of the words above and ends in `=` or `:` (`` `API_TOKEN`: mysecret123= ``), since it looks like the next name
- strings in a call or an index (`token = decode("...")`), also a string right behind a marker (`password=[REDACTED:secret]"..."`), which looks the same, and unquoted list items after the first on one line
- a block inside the quoted value of a secret name (`SECRET_YAML="password: |`), below its first line
- the lines of a block that are indented with tabs, which YAML does not allow
- items of plain words in a list or an array over several lines, and in code the strings of a tuple (`tokens = (`), and all items of a list that is cut before its closing bracket
- all items of a list on lines of their own in which one item is more than a word or a string: `${THIRD}`, `$(cat y)`, `{ a: b }`, or a list in the list
- in the lists and blocks on lines of their own, behind a line continuation, and in the strings after `password!:`, `API key: str =` or `(`: a value that holds a quote, a backslash or a name with `:` or `=` (in a list, then all of its items), and a string after a quote that can still be open (`x='`)
- the later lines of a quoted value that spans several lines
- other names with a space, such as `Token value: ...`, and letters only after `API key:`
- names in an index without quotes (`$config[password] = ...`), and names in other calls, such as `set("token", "...")`
- a string in triple quotes that is never closed, after its first line, and one that starts with a line break after an unquoted name and `:` (`password: """` and the value on the next line)
- a secret joined before a GitHub token (`secret:ghp_...`), which cannot be told from a user name
- the second of two strings joined into one value, when both hold a space
- what follows a literal `\n`, `\r` or `\t` in a value that is more than one plain or quoted word after `=` or `:`
- values in quotes that are escaped twice (`\\\"...\\\"`)
- a name and its value in separate blocks of a reply
- in a list or a block whose line breaks are a literal `\n`: strings in escaped quotes
- text between two markers in one word after an AWS key id
- after a bold name, and when a long chat is compacted: text joined to the end of an AWS secret access key by anything but `_`, `-`, `:` or `=` (`<secret>,more`, `<secret>.more`, `<secret>@more`), and a joined word that holds the keyword of a secret name (`<secret>_mytoken1`)

More than the secret can go too: in `secret: secretName: my-tls` both `secretName:` and `my-tls` are replaced, after a name in bold or backticks a type or another single word alone on its line, and anything in backticks (`` - `token`: string ``, `` - `secret`: `string` (required) ``), a number in code after a constant that ends in `_PASS`, and a private key start line that is only mentioned hides the rest of its message, in a compaction also all messages up to an end line mentioned later. This is a bounded safety net, so do not rely on it for sensitive output.

Network errors such as a failed name lookup, a timeout while connecting or a dropped connection are retried with backoff (10 attempts in all). An answer has 10 minutes to arrive and is not asked for again after that; when the endpoint cannot be connected to at all (for example nothing listens on that port), `yo` fails at once with curl's own error.

---

Back to the [README](../../README.md).
