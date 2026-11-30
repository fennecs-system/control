# Google Docs and Sheets

Agents can read and edit Google Docs and Sheets that you sign in with your own
Google account. Control holds the sign-in on the host; agents never see a token.
They can reach only the documents you allow for their chat, each as read-only or
read-write, and they cannot list or search your Drive.

Status: the core (`crates/google`) is built. The **Connect Google** button, the
sign-in callback and the agent tools arrive with the encrypted secrets vault,
which is where the sign-in is kept.

## One-time setup: your own Google client

Every Control user creates their own OAuth client. Control ships no shared one.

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
   client id. Put the client secret into the secrets vault from stdin, never in
   a file or a chat.
6. In Control, open **Accounts → Connect Google** and sign in. Google may show
   "Google hasn't verified this app": it is your own app, so choose
   **Advanced → Go to … (unsafe)**.

Google sends the browser back to `http://127.0.0.1:<port>/google/callback`, so
sign in from a browser on the Control host. For a server on another machine,
forward the port first (`ssh -L 8080:127.0.0.1:8080 host`) and use
`http://127.0.0.1:8080`. A tailnet address does not work: Google refuses
plain-HTTP redirects to non-loopback hosts, and Control admits only loopback.

## Giving agents a document

Agents name a document by URL or id. The first time a chat asks for a document,
you get a request naming the document and the mode, read or read-write. Only
you can approve it; it is never approved automatically. Document text returned
to agents is marked untrusted and is capped at 16,000 characters. Sheet values
are written as entered, so a formula an agent writes stays text.
