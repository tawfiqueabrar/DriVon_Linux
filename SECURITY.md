# Security

DriVon sees your screen, hears you, and can use your mouse and keyboard. Treat
it like any tool with those powers.

Report a vulnerability privately through this repository's **Security** tab,
not in a public issue.

## What it does to protect you

- **Nothing leaves before you agree.** DriVon names the companies that will
  get your screen, voice and app text, and connects only after you say yes.
  You can take that back in Settings, Privacy. Nothing goes to the makers of
  DriVon.
- **You can always stop it.** Esc twice ends the task and Live. In Drive,
  touching the mouse or keyboard pauses it.
- **Your word is the approval.** DriVon does what you tell it. It asks first
  before it pays, deletes or uses a password when you did not ask for that. A
  model or, without one, a list of words judges this, so it can miss a case.
  "Ask me before every risky step" in Settings, Safety, asks every time.
- **Passwords.** What is in a password field is never read. Password fields of
  the app in front are painted black in the pictures the model gets. That is
  best effort: a field an app does not report, or one that appeared
  less than about half a second ago, can still show, as the dots you see.
- **Keys** are in your keyring (GNOME Keyring, KWallet), never in a log. Without
  a keyring they are in `keys.json` in the folder below, which only you can
  read. The brain gets only the keys that the chosen models need.
- **Only this PC can reach the brain.** It listens on 127.0.0.1, and the app
  and the brain prove to each other that they belong together.
- **`open` is narrow.** The model can open web links, mail drafts, your own
  folders and installed apps, never a file, a script or a command.

## Good to know

- Your task history and logs are plain files in `~/.local/share/drivon`. They
  hold what you asked for and what was typed.
- The packages are not signed yet. `SHA256SUMS.txt` on the release page has
  their checksums.
- On X11, any program you run can see the screen and the keys, DriVon or not.
- On Wayland, Esc twice does not reach DriVon and password fields are not
  painted over. Use the Stop button.
- With the Local model, the screen stays on this PC. Live always needs Google
  or OpenAI.
