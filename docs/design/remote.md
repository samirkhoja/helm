# Remote access

How an iPhone uses Helm on a computer: what's built, what it protects
against, and what it doesn't.

The agents, repositories, credentials and tools stay on the computer. The
phone is a second pair of hands on the same threads: it sends requests to the
running app and shows what the app shows. There's no server in between that
holds anything, and no account.

## Parts

| Part | Role |
|---|---|
| `helm-remote-proto` | The messages, their framing, the pairing code and the bytes that get signed. No I/O. |
| `helm-remote` | Transport and security for both sides: iroh, pairing, the proofs of each connection, signature checks, limits. The host half is behind the `host` feature. |
| `helm-remote-client` | The phone's core: connecting and reconnecting, the thread replicas, Markdown and changes as things to draw. Exposed to Swift with UniFFI. |
| `helm-app` (`remote.rs`, `remote_settings.rs`, `workspace/remote.rs`) | The settings, the keys in the Keychain, and carrying out requests on the same code paths as clicks. |
| `ios/` | The SwiftUI app: screens, the Keychain, Face ID and the Secure Enclave. |
| `helm-remote-cli` in `helm-testkit` | A phone without the phone, for scripts. It runs the same core. |

## Reaching the computer

[iroh](https://www.iroh.computer) connects by public key instead of by
address. Both sides try a direct path through their routers. When that
doesn't work, encrypted packets go through a relay. No port has to be opened.

| Setting | Relay | What others learn |
|---|---|---|
| **From anywhere** (default) | n0's public relays | n0 sees the computer's public key, which relay it uses, both sides' IP addresses, and when and how much they talk. Never what. |
| **Through my own relay** | An `iroh-relay` you run, over `https` | The same, but only your relay sees it. Nothing is published. |
| **Same network only** | None | Nothing leaves your networks. A VPN of your own counts as one. |

The pairing code carries this choice, so a phone paired with one of the last
two never asks n0 for anything. Phones already paired learn a new address
when they next connect, so change the relay while they can still reach the
computer, or pair again.

To run a relay, see iroh's documentation for `iroh-relay`. Helm needs no
change to it. A relay can refuse to work, or note who talks to whom. It can't
read, change or invent anything.

## Who can do what

**Pairing.** The code holds the computer's public key, where to find it, and a
random 32-byte secret that works once, for five minutes. Both sides prove
that they know the secret without sending it, bound to this very connection.
Both then show the same six digits, and pairing only happens when you confirm
it on the computer. A code that was seen by someone else gets them as far as
that question.

**Every connection.** The computer only answers public keys it's paired with.
Then both sides prove that they have the key from pairing, bound to the
connection, before anything is asked or served.

**Approving.** Most requests, such as reading, writing to a thread, staging
and rejecting, only take a paired phone. These also take a fresh signature
over exactly what's approved:

- allowing what an agent asks for
- merging a worker's branch
- committing and pushing
- starting a swarm
- changing a setting that could lift approvals (anything but the model and how
  it thinks)
- merging a board's issue
- switching on Auto or Delegate, and allowing a command on a board
- changing, removing or settling what Delegate goes by, as it decides from that

The signing keys are made in the phone's Secure Enclave, can't leave it, need
Face ID or Touch ID for each use, and stop working when a face or finger is
added. A signature counts once, on the connection it was made for.

**Keys at rest.** Each paired computer has its own keys on the phone. They're
in its Keychain, readable only while the phone is unlocked, and never synced or
backed up. On the computer, the keys are in the operating system's credential
store, and the database holds only public ones.

**What was seen is what happens.** Each approval names what the phone was
shown. If that changed in the meantime, the computer refuses.

- An answer to an agent names the agent run, the request, and a hash of the
  tool call it's for: its title, input and changes.
- A merge names the commit the worker's branch forked from and the files it
  comes to, including work that isn't committed yet. The computer checks both
  when the merge is approved and again when it runs, which can be later if the
  worker is still finishing its turn.
- Committing a whole folder names the last commit and the files as they were
  reviewed: staged, unstaged and new ones. If they've changed, nothing is
  committed and what was staged stays as it was.
- A commit of chosen files names the staged tree that was reviewed, and a push
  names the branch and the commit.

The phone shows a call's whole input, unless its title, a change or its
description already does, word for word. Many tools, such as those from MCP servers, say what they're about to do
only there. Input that's too long to send along is cut and says so, and
**Show all of it** gets the rest. A card on the first screen has an **Allow**
only when everything that's asked for fits on it. Otherwise it leads to the
whole request.

The way back takes no signature: switching those off, taking an allowed command
back, pausing a board. Nor does answering a question an agent asked, or overruling
an answer Delegate gave: that's like writing to its thread. Overruling a command
Delegate turned down allows it from then on, and so does take one.

**What a phone can't do at all:** run commands itself, open files (other than
the changes git lists), see or change credentials, sign in, or add agents.

**Afterwards.** Settings lists the phones and what they did recently, and
Helm's database keeps the last 5000 things they asked for. **Remove** ends a phone's
connection and forgets its keys at once. Turns sent from a phone say so in the
thread.

## Quantum computers

Traffic recorded today could be decrypted by a quantum computer later, so key
exchange is hybrid, `X25519MLKEM768` only: a connection that would fall back to
classical key exchange fails instead. Approvals carry two signatures, P-256 and
ML-DSA-65, and both must hold.

iroh's own identities are Ed25519, which a quantum computer could forge. That
alone gets nobody in: each connection also needs the key from pairing, checked
with HMAC-SHA256. The TLS between either side and a relay is iroh's business
and may be classical. It only covers metadata.

## What this doesn't protect against

- **A compromised computer.** It holds the code and runs the agents.
- **An unlocked phone in someone else's hands.** Helm locks when it opens and
  after a minute away, and approvals still take Face ID. But whoever holds
  it open can read threads and write to agents, and what they write can make
  an agent do anything it's already allowed to do without asking.
- **An agent that's allowed to do too much.** The phone answers the same
  requests as the computer. It doesn't add a sandbox.
- **A sleeping or powered-off computer.** Helm can keep it from falling asleep
  while remote access is on. Closing a laptop's lid still puts it to sleep.

## Boards and Delegate

The lists hold a line for each issue on each board. The rest of an issue is asked
for when it's opened. Its line has a `version`, a hash of all there is about it, so
the phone knows when to ask again; Delegate has one for its decisions and records.
What an issue's agent is doing comes with its thread, so the lists aren't sent
again for every step.

- The computer says which steps an issue offers (`IssueDetail::steps`) and checks
  them again when one is asked for: the issue may have moved on.
- What an issue runs on, when it has that of its own, comes twice: to change
  (`IssueDetail::agent`) and in words (`runs_on`), since the phone may not know that
  agent's models. Editing an issue replaces it along with the text.
- A merge works as for a swarm: it names the commit and the files the phone showed.
  If the work changed, nothing is merged, and the issue says to look again.
- Those that wait for the human are marked in the lists rather than sent as a
  `WaitingItem`. An app from before boards reads past them instead of failing.
- An app that's newer than the computer finds no `delegate` in the lists, and shows
  no boards.

What Delegate learns from, "Forget everything", and starting to learn stay on the
computer, where the page says what would be sent first.

## Staying in sync

The lists say what each thread is doing, in a few words such as "Running npm
test", so the first screen can follow the work without opening a thread.

Each thread's events have a place in a sequence. The phone says how far it
got, and the computer sends what comes after, or the transcript again when
that's too long ago. iOS stops apps soon after they leave the screen, so
disconnecting is normal: coming back asks only for what was missed.

A request that got no answer is sent again under the same number after
reconnecting, and the computer carries out each number once.

Helm sends no push notifications yet. The phone shows what waits when it's
opened.
