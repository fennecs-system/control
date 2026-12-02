# Google Docs and Sheets

Agents can create Google Docs, and read and edit Google Docs and Sheets that you sign in with your own
Google account. Control holds the sign-in on the host; agents never see a token.
Reading a Doc by link or id uses the connected account's Google access without
another approval prompt. Editing an existing Doc requires write permission for
that chat. Sheets still require per-chat read or write permission.
Creating a Doc needs no per-document approval; `create` takes a title
and optional initial text. Later edits to that document still require approval.
Agents cannot list or search your Drive.

For editing tasks, the initial read runs automatically. The first edit requests
write permission; one approval covers subsequent edits in that chat.

The DM's Preview panel shows the latest eight document text snapshots, refreshed
after Control reads, creates or edits a Doc. It provides a link to the full Google
editor. Changes made outside Control appear after its next read; the panel does
not poll Google. Snapshots show up to 16,000 characters and use the conversation's
access controls. If initial text insertion fails after creation, the tool returns
the created document's URL and the error; edit that document rather than retrying
creation and making a duplicate.

Once Google is connected (at `/google`, linked from Manage → Integrations), agents
get two tools, `control_google_doc` and `control_google_sheet`. Neither is
listed while Google is not connected.

## One-time setup: your own Google client

Every Control user creates their own OAuth client. Control ships no shared one.
Control already implements the sign-in flow. The Google Cloud project registers
your local installation with Google; it does not host Control. Registration is
one-time setup, followed by the normal Google sign-in and consent screen.

1. In the [Google Cloud console](https://console.cloud.google.com/), create a
   project. If it offers **Personal mode**, choose it: the app is then limited
   to your own account, needs no verification and shows no warning.
2. Under **APIs & Services → Library**, enable the **Google Docs API** and the
   **Google Sheets API**.
3. Under **Google Auth platform → Audience**, if not in Personal mode, choose
   **External** and then **Publish app**. An app left in *Testing* loses its
   sign-in after 7 days.
4. Under **Data access**, add only
   `https://www.googleapis.com/auth/documents` and
   `https://www.googleapis.com/auth/spreadsheets`. Do not add a Drive scope.
5. Under **Clients**, create a client of type **Desktop app**. Give Control the
   client id. Save the matching client secret in Control's **Secrets vault**
   (`/secrets`) or use `control secrets add google-client-secret --tier standard` at its hidden
   prompt. Touch ID unlocks the vault; it does not mean a secret was saved.
6. In Control, open `/google` (Manage → Integrations → Google Docs & Sheets),
   save the client id, then press **Connect Google** and sign in. Google may show
   "Google hasn't verified this app": it is your own app, so choose
   **Advanced → Go to … (unsafe)**.

Google sends the browser back to `http://127.0.0.1:<port>/google/callback`, so
sign in from a browser on the Control host. For a server on another machine,
forward the port first (`ssh -L 8080:127.0.0.1:8080 host`) and use
`http://127.0.0.1:8080`. A tailnet address does not work: Google refuses
plain-HTTP redirects to non-loopback hosts, and Control admits only loopback.

The sign-in is stored only in the secrets vault, as `google-refresh-token`,
which only Control writes. `/google/callback` is the one page reachable
without Control's browser cookie (Google's redirect cannot carry it). It
accepts only a GET that finishes a sign-in you started from `/google`, once,
within 10 minutes.

If you registered a **Web application** client instead, enter the exact callback
address shown on the Google page under **Authorized redirect URIs**, including
the scheme, host, port and `/google/callback` path. Origins are a different field.

## The same connection in every interface

On this self-hosted node, all interfaces use the same Google connection, vault
and per-chat document grants. TUI and external MCP operations go through the
running server. `control secrets` also supports offline administration of the
local vault selected by the CLI's config/state directories; when targeting a
different server, use `control tool control.secrets JSON` to manage its vault.

| Action | Web | CLI | TUI | External MCP |
| --- | --- | --- | --- | --- |
| Setup/status | Integrations → Google | `control google status` | `/google status` | `control.google`, action `status` |
| Save client id | Google setup form | `control google client ID` | `/google client ID` | `control.google`, action `client` |
| Secret entry | Secrets vault password field | `control secrets add google-client-secret --tier standard` | `/google secret` (masked prompt) | `control.secrets` returns private entry URL, or imports a private local `source` file |
| Connect | Connect Google | `control google connect` | `/google connect` | `control.google`, action `connect` |
| Disconnect | Disconnect Google | `control google disconnect` | `/google disconnect` | `control.google`, action `disconnect` |
| Create/read/edit | Google → Create, read or edit a document | `control google doc CHAT JSON` / `sheet CHAT JSON` | `/google doc CHAT JSON` / `sheet CHAT JSON` | `control_google_doc` / `control_google_sheet`, with `chat_id` |
| Vault management | Secrets vault | `control secrets …` | `/secrets …` | `control.secrets`, CLI-style `args` |

Connect from CLI/TUI/MCP returns an authorization URL to open in your browser;
Google completes the same callback. Secrets never belong in chat or MCP values.
For an automated import, `control.secrets` accepts a private regular source file
on the server, limited to 64 KiB; it returns only metadata. The private file is
not removed automatically. No operation reveals stored values. Vault setup,
rekeying and recovery use server-local paths, including paths with spaces in
the web fields and MCP argument arrays. TUI `/secrets add NAME --tier TIER` opens masked
input; add `--replace` explicitly to replace an existing value.

For example: `control google doc CHAT '{"document":"DOC_URL","action":"append","text":"Hello"}'`.
`control tool NAME JSON` and TUI `/tool NAME JSON` provide the same operator MCP
operations directly. Both `control mcp` modes advertise the Google tools even
before connection, so an assistant can discover local setup instead of suggesting
an unrelated hosted integration. Workers receive only the document tools while
connected; they cannot configure the vault, select another chat's grants or
perform OAuth setup.

## Giving agents a document

Agents name a document by URL or id. The first time a chat asks for a document,
you get a request naming the document and the mode, read or read-write. Only
you can approve it; it is never approved automatically. Document text returned
to agents is marked untrusted and is capped at 16,000 characters. Sheet values
are written as entered, so a formula an agent writes stays text.

The Google client secret and refresh token use the Standard access tier. With a
hardware factor, select **Unlock** on the Google page or use `control google
unlock`, `/google unlock`, or action `unlock` on `control.google`. Background
refreshes reuse that session and never prompt for hardware approval. A new
hardware-backed sign-in needs a positive `auto_lock_seconds` in the node's
`secrets.json` so the session can cover the browser callback. With no hardware
factor, Standard access reads the local key file on each use.
