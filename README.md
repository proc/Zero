# zero

A GPU-rendered terminal emulator in Rust, in the spirit of iTerm2: tabs, split
panes, scrollback, selection, and true colour. Rendering goes through `wgpu`
(Metal on macOS, Vulkan/DX12 elsewhere): every cell background, glyph, cursor
and UI element is an instanced quad drawn in one draw call from a glyph atlas.

## Run

```bash
cargo run --release
```

Headless render to a PNG (no window needed, exercises the same GPU pipeline):

```bash
cargo run --release -- --snapshot out.png --exec 'ls -la'
```

## Shortcuts

| Keys | Action |
| --- | --- |
| Cmd+N / Cmd+Shift+W | New window / close window |
| Cmd+` / Cmd+Shift+` | Next / previous window |
| Cmd+Shift+S / Cmd+Shift+R | Save / restore a window arrangement |
| Cmd+Opt+F | Open the password manager |
| Cmd+O | Profiles: open a tab, window or split with a profile, or switch this pane |
| Cmd+T / Cmd+W | New tab / close pane (closes the tab when it is the last pane) |
| Cmd+D / Cmd+Shift+D | Split side by side / split stacked |
| Cmd+] / Cmd+[ | Next / previous pane |
| Cmd+Opt+Arrows | Focus pane in that direction |
| Cmd+Shift+Enter | Maximize the focused pane, or put the others back |
| Ctrl+Cmd+Arrows | Swap the focused pane with the one in that direction |
| Cmd+Opt+T | Move the focused pane to a tab of its own |
| Cmd+Z | Undo close: bring back the pane or tab just closed |
| Cmd+Shift+] / Cmd+Shift+[, Cmd+Right / Cmd+Left | Next / previous tab |
| Cmd+1 … Cmd+9 | Jump to tab (9 = last) |
| Cmd+C / Cmd+V / Cmd+A | Copy selection / paste / select all |
| Cmd+Shift+C | Copy mode: select with the keyboard |
| Cmd+Shift+H / Cmd+Opt+S | Paste history / snippets |
| Cmd+Shift+; | Command history (shell integration) |
| Cmd+; | Autocomplete what is being typed |
| Cmd+Shift+E | Show or hide timestamps |
| Cmd+Opt+B | Instant replay: step back through what the screen showed |
| Cmd+Opt+I / Cmd+Shift+I | Broadcast input to the tab's panes / to every tab's panes |
| Cmd+K | Clear buffer and scrollback |
| Cmd+Shift+Up / Cmd+Shift+Down | Jump to previous / next prompt (shell integration) |
| Cmd+Shift+A | Select the output of the last command (shell integration) |
| Cmd+F, Cmd+G / Cmd+Shift+G | Find, next (older) / previous (newer) match |
| Cmd+= / Cmd+- / Cmd+0 | Text bigger / smaller / back to each profile's size (whole window) |
| Cmd+Enter | Toggle fullscreen |
| Cmd+Shift+B | Show or hide the status bar |
| Cmd+, | Settings |
| Shift+PageUp / PageDown, Cmd+Up / Down / Home / End | Scroll history |

On macOS the tabs sit in the title bar beside the window buttons (iTerm2's
Minimal theme); drag the window by the space around the buttons, or by the tab
itself when there is only one. Settings → Appearance switches to a separate
tab bar below the title bar.

Tabs fill the tab bar. Hover a tab for its close button, middle-click to close,
drag to reorder, and click `+` for a new tab. A dot marks background tabs with
new output (blue) or a bell (yellow); titles come from the running program.

## Inline images

Zero shows images in the terminal using iTerm2's protocol, so iTerm2's
`imgcat` and anything else that speaks it (for example `viu`, `chafa -f iterm`,
`matplotlib` backends) work:

```bash
imgcat photo.jpg
imgcat -W 40 diagram.png     # 40 cells wide
```

PNG, JPEG, GIF, WebP and BMP are understood, and animated GIF, PNG (APNG) and
WebP files play, looping, for as long as they are on screen. An image takes a block of cells and scrolls with the text, into the
scrollback too. Sizes can be given in cells, pixels or percent, and an image
wider than the space left on its line is scaled down to fit. Typing or erasing
over part of an image uncovers those cells; Cmd+K clears images with
everything else. Very large pictures are scaled down to 4096 pixels on their
longer side when they arrive.

Animations larger than 2048 pixels on a side, or needing more than about
190 MB once decoded, are shown as a still of their first frame.

The protocol can also ask a terminal to save a file to disk. Zero ignores
that: output on your screen cannot write files.

### Sixel and kitty graphics

The two other common ways for programs to draw pictures work as well:

- **Sixel** (`DCS q`), produced by ImageMagick (`magick photo.jpg sixel:-`),
  libsixel's `img2sixel`, gnuplot, `chafa -f sixel` and many others. One sixel
  pixel is one screen pixel; unset pixels are transparent.
- **The kitty graphics protocol**, used by `kitten icat`, `timg`, `viu`,
  `chafa -f kitty`, file managers such as yazi and ranger, and plotting
  libraries. Supported: PNG and raw RGB/RGBA data sent directly (optionally
  compressed, optionally in chunks), display at a size in cells or of a part
  of the image, displaying a stored image several times, queries, and
  deletion.

Programs find these out by asking, and Zero answers: sixel is advertised in
the device attributes, kitty queries get a reply, and the window and cell
sizes in pixels are reported (`CSI 14 t`, `CSI 16 t`).

Not supported in the kitty protocol: its own frame-by-frame animation
commands, Unicode placeholders,
layering images under text, and transmission by file name or shared memory.
The last is refused on purpose, since it would let terminal output make Zero
read files; programs fall back to sending the data directly.

## Combining characters and emoji

A character and the marks combined with it (e.g. `e` + `◌́`) share one cell and
are drawn as one glyph. Emoji built from several code points do too: families
and professions joined with zero-width joiners, skin tones, flags, keycaps, and
symbols turned into emoji by a variation selector. Each such emoji is two
columns wide. Selection, copy, search and triggers see the full sequence.

Programs that measure text themselves may count columns differently for the
newest emoji; that is a disagreement about widths between programs and
terminals in general, not something a terminal can settle on its own.

## Input methods

Input methods work: Japanese, Chinese and Korean input, dead keys (Option+E
then E for é, when Option is not acting as Meta), and the emoji picker
(Ctrl+Cmd+Space). Text being composed is shown underlined at the cursor and
reaches the program only when you commit it; the candidate window opens beside
the cursor. The find field accepts composed text too. Holding a key repeats
it, as in any terminal, instead of opening the macOS accent menu.

## Ligatures

With a font that has programming ligatures (Fira Code, JetBrains Mono,
Cascadia Code, …), sequences such as `->`, `=>`, `!=`, `>=` and `===` are
drawn joined. The text itself is unchanged: selection, search and copying see
the original characters, and each still occupies its own cell. The ligature
under the cursor is drawn as plain characters so you can see what you are
editing. Only runs of punctuation are shaped, so letter ligatures like `fi`
are not applied. Settings → Text → "Use ligatures" turns this off per profile;
fonts without ligatures look the same either way.

## Resizing

Changing the window's width rewraps the text: lines that were wrapped flow to
the new width, in the scrollback as well as on screen, and widening the window
again restores them. The scroll position, the cursor and the prompt marks stay
on the text they were on. Lines a program ended itself, such as a table drawn
to the old width, are separate lines and stay as they are. Full-screen programs
(the alternate screen) redraw themselves instead.

With shell integration, the prompt being typed at is cleared just before a
width change so that the shell's own redraw lands cleanly; without it, zsh
may leave part of a multi-line prompt behind after a resize.

## Shell integration

With shell integration the shell tells Zero where each prompt is, when a
command starts and how it ended, and which directory it is in.

- A mark appears in the margin beside every prompt: blue once its command
  succeeded, red if it failed, yellow while it is running.
- Cmd+Shift+Up and Cmd+Shift+Down jump to the previous and next prompt.
- Cmd+Shift+A selects the output of the last command, ready to copy.
- New tabs, splits and Cmd+clicked relative paths use the directory the shell
  reported, which also works where asking the OS cannot (for example `sudo -s`).
- Optionally (Settings → Terminal), a notification is posted when a command
  that ran for 10 seconds or more finishes in a tab or window that is not in
  front.

**zsh** needs no setup: Zero loads the integration when it starts the shell,
then hands over to your own startup files untouched. For **bash**, add to
`~/.bashrc`:

```bash
[ -n "$ZERO_SHELL_INTEGRATION" ] && source "$ZERO_SHELL_INTEGRATION/zero.bash"
```

For **fish**, add to `~/.config/fish/config.fish`:

```fish
test -n "$ZERO_SHELL_INTEGRATION"; and source "$ZERO_SHELL_INTEGRATION/zero.fish"
```

The scripts live in `~/.config/zero/shell/`; copy one to a remote machine and
source it there to get marks over ssh. Any shell or prompt that emits the
standard OSC 133 marks works too. Settings → Terminal turns the integration,
the marks and the notification on and off per profile.

## Status bar

A strip along the bottom of the window (or the top) that says where the
focused pane is and how the machine is doing. Cmd+Shift+B shows and hides it;
Settings → Appearance → Status bar has the same switch, the position and
what it shows. In the config file:

```
status_bar = true
status_bar_top = false
status_bar_components = directory, git, job, spacer, cpu, memory, clock
```

The components appear in the order written. `spacer` pushes what follows to
the right; anything that is not a component's name is shown as written
(`"on call"`, `prod`).

| Component | Shows |
| --- | --- |
| `directory` | The focused pane's working directory (`~` for home; long paths keep their end) |
| `git` | The branch checked out there, or a commit's short hash |
| `job` | The program in the foreground: the shell, or what it is running |
| `user`, `host` | User name; the host the shell reports (shell integration), else this machine's |
| `size` | Columns × rows |
| `cpu`, `memory`, `battery` | CPU use across all cores, memory in use, battery charge |
| `clock` | The time, 24-hour |

A component with nothing to say (no repository, no battery) is left out, and
when the window is too narrow the ones at the end go first. The bar follows
the focused pane and updates within a second; the meters are sampled every
two. The git branch is read from the repository's files: Zero never runs
`git` (or anything else) for the bar, so entering an untrusted directory
cannot make it execute something. That is also why it shows the branch only,
not whether there are changes. The components are not clickable.

## Window arrangements

An arrangement is a snapshot of every open window: where each one is and how
big, its tabs, how they are split, and each pane's profile and working
directory.

- **Cmd+Shift+S** saves the open windows under a name you type. Choosing a
  name already in the list (↑/↓, or a click) replaces that arrangement.
- **Cmd+Shift+R** lists the saved arrangements; Return (or a click) opens
  one, Cmd+Backspace deletes it.
- **Settings → General → Startup** picks an arrangement to open when Zero
  starts, instead of one new window (`startup_arrangement = Work` in the
  config file). `zero --arrangement Work` does it for one launch.

Restoring opens the arrangement's windows beside the ones you already have.
It brings back the layout, not the programs: each pane starts its profile's
command (your shell, usually) in the directory it was saved in. Scrollback
and running programs are not saved (see "Session restoration" for what
comes back when Zero is reopened).

Some things are filled in when they have changed since: a profile that no
longer exists is replaced by the default one, a directory that has gone by
the profile's usual starting directory, and a window whose place is no
longer on any screen is put where the system likes. The hotkey window and
tmux's tabs are not part of an arrangement.

Arrangements live in `~/.config/zero/arrangements`, a plain text file.

## Smart selection

A double-click selects what you most likely meant, not just the letters
under the pointer:

- a **URL or hyperlink**, whole, even where it holds commas or brackets or
  wraps onto the next row, and without the punctuation after it;
- a **quoted string** or a **bracketed group** (`( )`, `[ ]`, `{ }`, `< >`),
  quotes and brackets included, when you double-click the quote or bracket
  itself; inside it, a double-click still picks a word;
- otherwise the **word**: letters, digits and `_-./~:@%+#?&=`, so paths,
  `file.rs:12`, e-mail addresses and options stay in one piece. It follows a
  word that wraps onto the next row, and leaves off a full stop, colon or
  question mark that only ends the sentence.

Dragging after the double-click extends the selection by the same units.
Untick **Settings → General → Selection → Double-click selects URLs…**
(`smart_selection = false`) to get plain words back.

## Copy mode

**Cmd+Shift+C** lets you select text without the mouse. A cursor of its own
(amber) appears where the program's cursor is; the pane's corner says `COPY
MODE`. Move it with vi's keys through the screen and all of the history,
start a selection, and copy. Nothing you type reaches the program until you
leave, and its output keeps arriving meanwhile.

| Keys | |
| --- | --- |
| `h` `j` `k` `l`, arrows | Move |
| `w` `b` `e` | Next word, previous word, end of word |
| `0` `^` `$`, Home, End | Start of the line, its first character, its end |
| `g g`, `G` | First line of the history, last line |
| `H` `M` `L` | Top, middle, bottom of what is showing |
| Ctrl+B / Ctrl+F, Page Up / Down | A page up / down |
| Ctrl+U / Ctrl+D | Half a page up / down |
| `v` or Space, `V` | Select characters, select whole lines |
| `o` | Jump to the other end of the selection |
| `/` or `?` | Find: type, then Return to go back to the cursor, now on the match |
| `n` `N` | Next (older) / previous (newer) match |
| `y` or Return | Copy the selection and leave |
| Esc | Drop the selection; without one, leave |
| `q`, Ctrl+C, Cmd+Shift+C | Leave |

Cmd+C copies without leaving. Not in it: rectangular selection, counts
(`5j`), and vi's `f`/`t`, marks and registers. The shortcut can be changed
in Settings → Keys (`key.copy_mode`).

## Paste history and snippets

Two lists of text to paste again, in one panel. Type to filter, ↑/↓ to
choose, **Return** (or a click) to paste, **Tab** to switch to the other
list, Esc to close.

**Paste history, Cmd+Shift+H.** The last 20 things you copied or pasted in
Zero, newest first, each shown on one line with its line breaks marked `⏎`.
Cmd+Backspace forgets an entry. The history is kept in memory only and is
gone when Zero quits: the clipboard is where passwords pass through, and
nothing from it is written to disk. (Passwords entered by the password
manager never touch the clipboard or this list.)

**Snippets, Cmd+Opt+S.** Text you saved under a title: commands you run
often, a query, a greeting. A snippet that ends with a line break runs when
pasted; one that does not waits for you to press Return. Make them in any
of three ways:

- **Settings → Snippets** has an editor: a list, a title and a multi-line
  text box.
- In the paste history, **Cmd+S** saves the chosen entry as a snippet; type
  a title and press Return.
- Select text in the terminal, open Snippets, and **Cmd+S** saves the
  selection the same way.

Cmd+Backspace, pressed twice, deletes a snippet. A title already in use
replaces that snippet.

Pasting from either list is an ordinary paste: it is bracketed when the
program asks for that, and goes to every pane while input is being
broadcast.

Snippets live in `~/.config/zero/snippets`, a plain text file readable only
by you, which you can also edit by hand:

```text
[snippet Restart the app]
| ssh prod
| sudo systemctl restart app
|
```

Each line of the text follows `| `; a final `|` on its own is the line
break that makes it run.

## Panes: maximize, swap, move, undo close

- **Maximize, Cmd+Shift+Enter.** The focused pane takes the whole tab; the
  others stay as they are behind it, still running, and a tag in the
  pane's corner says how many are hidden. The same shortcut puts them back,
  as does moving the focus to another pane or splitting.
- **Swap, Ctrl+Cmd+Arrow.** The focused pane changes places with its
  neighbour in that direction. The splits stay as they are; the focus goes
  with the pane.
- **Move to a tab, Cmd+Opt+T.** The focused pane leaves its splits for a
  new tab of its own, beside the current one.
- **Undo close, Cmd+Z.** A pane or tab you close (Cmd+W, a tab's close
  button) is not ended at once: for five seconds Cmd+Z brings it back where
  it was, with its program still running and nothing lost. Close several
  and Cmd+Z brings them back newest first. A pane returns to exactly its
  old place if its tab has not changed since; otherwise it splits off the
  focused pane, or gets a tab if its tab is gone. **Settings → General →
  Closing** sets the time (`undo_close_seconds`; 0 closes at once).

What undo close cannot bring back: a window (closing a window's last pane
or tab closes it at once), a pane whose program exited by itself, panes
closed through the scripting API, and tmux's panes and windows, which tmux
closes. While a closed pane waits it is not shown and its output is not
read, so a busy program pauses until it is back or gone for good.

Swapping and moving are not for tmux's tabs, whose layout is tmux's.

## Instant replay

**Cmd+Opt+B** takes the focused pane back in time: it shows the screen as
it was, a frame at a time. Use it for what scrollback cannot give back: a
progress bar's earlier state, what a full-screen program showed before it
redrew, a message that was overwritten.

| Keys | |
| --- | --- |
| ← / → | One frame back / forward |
| Shift+← / Shift+→ | Ten frames |
| Home / End | The oldest frame / the present |
| Esc, Return, `q`, Cmd+Opt+B | Back to the present |

A bar along the top of the pane says when the frame is from, how long ago
that was, and where it is in the recording. You can select and copy from a
frame with the mouse as usual. The program keeps running and its output
keeps being recorded while you look; nothing else you type reaches it, and
clicks are not reported to it.

Each pane's screen is recorded as output arrives, at most ten times a
second. Lines that have not changed are kept once however many frames show
them, so a session at a prompt costs very little and one pouring out a
build log costs the most. A pane may use 4 MB for this by default
(**Settings → General → Instant replay**, `instant_replay_mb`; 0 records
nothing), after which the oldest frames go. Recordings are kept in memory
only and go with the pane; they are not part of session restoration.

Not replayed: the scrollback (a frame is the screen alone), inline images,
and tmux's panes.

## Timestamps

**Cmd+Shift+E** shows, down the right edge of every pane in the window,
when each line was last written: `14:02:37`, or `11-28 14:02:37` for a line
from another day. A run of lines written in the same second says the time
once, at its first line. The same shortcut hides them again.

Every line is stamped as it is written, whether or not the times are
showing, so they are there for output that arrived earlier, and they stay
with their text when the window is resized. Lines brought back by session
restoration have no time: the times are not saved.

## Command history

**Cmd+Shift+;** lists the commands you have run in Zero, newest first, each
with how it ended (`✓`, or `✗` and the exit status), how long it took if
that was a second or more, when, and in which directory. Type to filter;
**Return** (or a click) pastes the command at the prompt without running
it, so you can look at it or change it first. **Cmd+S** saves the chosen
command as a snippet, **Cmd+Backspace** forgets it, and **Tab** moves on to
the paste history and the snippets, which share the panel.

It needs shell integration, which is how Zero learns where a command starts
and ends. zsh and fish hand Zero the command line itself; with bash, and
with prompt themes that send the marks themselves, Zero reads it off the
screen after the prompt. A command run again is listed once, as it went the
last time.

The last 500 commands are kept in `~/.config/zero/command_history`,
readable only by you, so the list is still there after a restart. Two ways
to keep things out of it:

- a command typed after a **space** is never recorded, the same custom
  shells have for their own history;
- untick **Settings → General → Command history** (`save_command_history =
  false`) and nothing is written to disk: the file is removed and the list
  lasts only until Zero quits.

## Autocomplete

**Cmd+;** finishes what you are typing from what is already in the
terminal. Suggestions come from two places:

- **commands** in the command history that start with the line you have
  typed so far (with nothing typed: your latest commands). This needs shell
  integration, which is how Zero knows where the prompt ends;
- **words** on the screen and in the last 2,000 lines of scrollback that
  start with the word before the cursor, the nearest first. A word is
  matched whole (`src/re` finds `src/render.rs`) and by its last piece (the
  `re` after the slash finds `render`), so paths, options and names in
  earlier output all complete.

One suggestion is typed straight away. Several are listed: type to narrow
them, ↑/↓ to choose, Return (or a click) to type the rest, Esc to cancel.
With nothing to suggest there is a beep.

What is typed is only the rest of the word or command, as if you had typed
it; nothing is run. Matching is exact about upper and lower case. Commands
of several lines are not offered, since typing one would run its first
line.

## Broadcast input

Type once, into several sessions at the same time.

- **Cmd+Opt+I** sends what you type to every pane of the front tab.
- **Cmd+Shift+I** sends it to every pane of every tab in the window.

The same shortcut again switches it off; choosing one ends the other. Panes
that are receiving have a red line along the top and a `BROADCAST` tag in
the corner. Splits and tabs opened meanwhile join in.

What is broadcast: keys, pasted text, and text from an input method. Each
pane gets a key the way its own program expects it, so arrow keys work in a
shell and an editor side by side. What is not: passwords from the password
manager (they go to the focused pane only), mouse clicks, text sent by
triggers or the scripting API, and anything typed in another window.

Broadcasting to a tab applies while that tab is in front. It is not
remembered across restarts.

## Session restoration

When Zero opens, it brings back the windows that were open when it last
stopped: their places and sizes, tabs, splits, each pane's profile and
working directory, and what each pane showed, colours and scrollback
included (the last 10,000 lines of each).

- **Quitting** (Cmd+Q) keeps the session for next time. So does anything
  that stops Zero without asking: a crash, a restart, a power cut. The
  session is written to disk every five seconds while Zero runs, so at most
  the last few seconds are missing.
- **Closing** is closing: a window, tab or pane you close is not restored,
  and after closing the last window (or exiting its last shell) Zero starts
  next time with one new window.
- **Programs are not brought back.** Each pane starts its profile's command
  (your shell, usually) afresh in the directory it was in. What it showed
  before is above a `── Session restored ──` line; the new prompt is below.
  A pane that was in a full-screen program (an editor, `less`) comes back
  showing what was on the screen behind it.

Not restored: inline images, the prompt marks of shell integration, the
hotkey window and tmux's tabs. `zero --profile` and `zero --arrangement`
open what they ask for instead of the last session, and a restored session
takes the place of the arrangement set to open at launch.

Because of this, what your sessions show is kept on disk, in
`~/.config/zero/session`, readable only by you. (Passwords typed at a
prompt are not echoed, so they are not in it; anything a program printed
is.) To have none of it, untick **Settings → General → Startup → Last
session** (`restore_session = false`): the folder is emptied and Zero opens
with one new window, or your startup arrangement, as before.

If two copies of Zero run with the same config, the first one owns the
session; the second neither restores nor saves.

## Password manager

**Cmd+Opt+F** opens a list of saved passwords. Pick one and Return types it
into the focused session, followed by Return, as if you had typed it.

- Passwords are kept in the macOS Keychain (service "Zero Password Manager",
  visible in Keychain Access), never in Zero's own files, its log or the
  clipboard.
- Opening the panel asks macOS for Touch ID or your login password. Settings
  → General → Password manager turns that off (`password_manager_auth =
  false`).
- Type to narrow the list; ↑↓ move. **Option+Return** enters the password
  without the Return after it.
- **Cmd+N** adds an account: a name, then the password (shown as dots; Cmd+V
  pastes). **Cmd+E** changes the selected account's password.
  **Cmd+Backspace**, pressed twice, deletes it.
- If no program is reading a password (the terminal is at a shell prompt, say,
  where it would be shown and run as a command), the first Return only warns;
  a second one enters it anyway. Sessions inside tmux cannot be checked and
  never warn.
- Zero is signed ad hoc, so every rebuilt copy is a new program to the
  Keychain: the first time a rebuilt Zero reads a password saved by an older
  one, macOS asks for your login password ("Always Allow" settles it for that
  copy).

## Scripting API

Other programs can drive Zero: open windows, tabs and splits, type into
sessions, read their screens, and hear about what happens in them.

It is **off by default**. Switch it on in Settings → General → Scripting
(`scripting_api = true`). While it is on, any program running as you can type
into every session and read every screen, which is the point, but also why it
is a switch. The socket (`~/.config/zero/api.sock`) is created for your user
alone and each caller's user is checked. The password manager cannot be
reached through it.

### From the shell

`zero api <method> [key=value ...]` sends one request to the running Zero and
prints the answer as JSON (the binary is `Zero.app/Contents/MacOS/zero`):

```sh
zero api list                                   # windows, tabs, panes
zero api send_text text='make test' enter=true  # type into the focused pane
zero api get_text pane=1.2 lines=200            # screen plus 200 lines of scrollback
zero api split direction=down dir=/var/log
zero api new_tab profile=Production
zero api set_badge text='deploying'
zero api subscribe                              # print events until Ctrl+C
```

A pane is named the way `list` names it: window and pane, like `1.2`. Without
`pane`, the focused pane is meant. Every session has its own name in
`$ZERO_PANE`, so a script can address the pane it runs in.

| Method | Parameters | Does |
| --- | --- | --- |
| `version` | | API version, methods, events |
| `list` | | Every window, its tabs, and each pane's title, directory, job, size, profile |
| `get_text` | `pane`, `lines` | The pane's screen, with that many lines of scrollback before it |
| `send_text` | `text`, `pane`, `enter` | Types the text; `enter=true` presses Return after it |
| `new_window` | `profile`, `dir` | Opens a window |
| `new_tab` | `window`, `profile`, `dir` | Opens a tab |
| `split` | `pane`, `direction` (`right`, `down`), `profile`, `dir` | Splits a pane |
| `close_pane` | `pane` | Closes a pane (and its tab or window, if it was the last) |
| `focus` | `pane` | Brings a pane, its tab and its window to the front |
| `set_profile` | `pane`, `profile` | Gives a pane another profile |
| `set_badge` | `pane`, `text` | Sets the badge format; `null` goes back to the profile's |
| `set_user_var` | `pane`, `name`, `value` | Sets a variable badges show as `\(user.name)` |
| `action` | `name`, `window` | Runs a shortcut's action by its id, e.g. `split_right`, `fullscreen` |
| `profiles`, `arrangements` | | Their names |
| `save_arrangement`, `restore_arrangement` | `name` | As Cmd+Shift+S and Cmd+Shift+R |
| `subscribe` | | Events arrive on this connection from now on |

### From any language

Connect to the socket and send one JSON object per line; each is answered by
one line. `id` is echoed back, so answers can be told apart from events.

```python
import json, os, socket

sock = socket.socket(socket.AF_UNIX)
sock.connect(os.path.expanduser("~/.config/zero/api.sock"))
conn = sock.makefile("rw")

def call(method, **params):
    conn.write(json.dumps({"id": 1, "method": method, "params": params}) + "\n")
    conn.flush()
    answer = json.loads(conn.readline())
    if not answer["ok"]:
        raise RuntimeError(answer["error"])
    return answer["result"]

pane = call("new_tab", dir="/tmp")["pane"]
call("send_text", pane=pane, text="ls -l", enter=True)
print(call("get_text", pane=pane)["text"])
```

After `subscribe`, lines like these arrive as things happen (use a second
connection for requests, or skip lines that have an `"event"` key):

```json
{"event": "pane_opened", "pane": "1.3", "title": "zsh", "directory": "/tmp"}
{"event": "command_finished", "pane": "1.3", "exit": 0}
```

The events are `pane_opened`, `pane_closed`, `focus_changed`,
`title_changed`, `directory_changed` and `command_finished` (which needs shell
integration). A request line may be up to 1 MB; 16 programs may be connected
at once. If the path of your config directory is too long for a Unix socket,
`ZERO_API_SOCKET` names another place, for Zero and for `zero api` alike.

## Badges

A badge is a large, faint label in the top right corner of a pane, behind its
text: a way to tell the production shell from the others at a glance. Each
profile can have one (Settings → Appearance → Badge), with its colour and
opacity:

```
[profile Prod]
badge = PROD \(session.hostname)
badge_color = #ff0000
badge_opacity = 0.5
```

`\(name)` placeholders, as in iTerm2, are filled in for each pane:

| Variable | Stands for |
| --- | --- |
| `session.name` | The pane's title |
| `session.path` | Its working directory |
| `session.hostname`, `session.username` | Host (as the shell reports it, else this machine) and user |
| `session.jobName` | The program in the foreground |
| `session.columns`, `session.rows` | The grid's size |
| `session.profileName` | The profile's name |
| `user.NAME` | A variable the shell set |

A program can set the badge of its own pane, and define variables, with
iTerm2's escape sequences (values in base64). An empty format removes the
badge:

```
printf '\033]1337;SetBadgeFormat=%s\007' "$(printf '%s' '\(user.gitBranch)' | base64)"
printf '\033]1337;SetUserVar=gitBranch=%s\007' "$(git branch --show-current | base64)"
```

The label is one line, as large as fits half the pane's width and a fifth of
its height. Emoji in it take the badge's colour.

## Hotkey window

A terminal that drops down from the top of the screen when you press a
shortcut anywhere, in any application, and goes away when you press it again.
Choose the shortcut in Settings → Keys → Hotkey window (for example
`alt+space` or ``ctrl+` ``), or in the config file:

```
hotkey = alt+space
```

The window spans the screen below the menu bar, floats above other windows and
appears on every desktop, including over full-screen applications. It keeps its
tabs, splits and running programs between appearances, and the focus goes back
to the application you were in when it hides. By default it also hides when it
loses the keyboard focus, and it slides down and back up (a checkbox turns the
slide off). Its height (as a share of the screen) and profile are
set in the same place.

Zero has to be running for the shortcut to work; it keeps running with only
the hidden hotkey window once that has been opened. The shortcut needs at least
one of Cmd, Ctrl or Option (or be a function key), since it is taken away from
every other application while Zero runs. No special permission is needed.

## tmux integration

Run tmux in control mode and Zero shows the session natively: every tmux
window is a tab and every tmux pane a split, with Zero's own scrollback,
selection, search and rendering, while the programs keep running inside tmux.

```bash
tmux -CC new-session        # or: tmux -CC attach
```

The tab you ran it in becomes the connection (it says so); tmux's windows open
as tabs after it. In those tabs the usual shortcuts act on tmux:

| Keys | In a tmux tab |
| --- | --- |
| Cmd+T | New tmux window |
| Cmd+D / Cmd+Shift+D | Split the pane (side by side / stacked) |
| Cmd+W | Kill the pane; the tab's close button kills the window |

Resizing the Zero window resizes the tmux windows. Attaching to a session that
already has windows restores what each pane was showing. To detach, press Esc
in the connection tab or close it; the session keeps running and can be
attached again from any terminal. Changes made from elsewhere (another client,
or tmux commands) show up as they happen.

Limits: pane sizes are tmux's to decide, so dividers in a tmux tab cannot be
dragged; all windows of a session open as tabs of the one Zero window; and
tmux running inside a tmux tab is shown as plain text, not nested natively.
Requires tmux 3.0 or later.

## Triggers

A trigger watches a profile's output for a regular expression and does
something when a line matches. Settings → Triggers edits the triggers of the
profile being edited.

| Action | What it does |
| --- | --- |
| Highlight Text | Recolours every match (text and/or background); the colours stay in the scrollback |
| Ring Bell | Plays the alert sound and marks the tab |
| Post Notification | Shows a notification with your text |
| Send Text | Types your text into the session |
| Run Command | Runs a shell command in the session's directory |

Lines are checked when the program finishes them. Tick **Instant** to also
check the line still being written, which prompts need since they do not end
with a newline; an instant trigger fires once per line. Nothing fires inside
full-screen programs (the alternate screen).

In notification and sent text, `\0` is the match, `\1`–`\9` its groups, and
`\n`, `\t`, `\e` are Return, Tab and Escape. A command receives the match
and groups as `$0`, `$1`, … rather than having them pasted in, so text from the
terminal can never be run as shell code: write `say "$1"`. Patterns use Rust
`regex` syntax and are case-sensitive; start one with `(?i)` to ignore case.
Notifications and commands are limited to ten a second per window.

In the config file a profile's triggers look like this:

```
triggers = 1
trigger.1.regex = "^Continue\? \[y/n\]"
trigger.1.action = send
trigger.1.text = "y\n"
trigger.1.instant = true
```

Actions are `highlight` (with `fg` and `bg` colours), `bell`, `notify`, `send`
and `run`.

## Profiles

A profile is a named set of settings: font, colours, cursor, window size,
transparency, command, working directory and terminal behaviour. Every pane
has its own, so one tab can hold splits with different fonts and colours. The
tab bar and the window's own properties (blur, bell, Option key) follow the
focused pane. Cmd+T and Cmd+N use the default profile; Cmd+D splits with the
focused pane's profile.

Cmd+O (or right-clicking `+`) lists the profiles. Return opens a tab with the
selected one, Shift+Return a window, Cmd+Return a split beside the focused
pane (Cmd+Shift+Return below it), and Option+Return switches the focused pane
to it; 1–9 pick directly with the same modifiers. `zero --profile Name` starts
with a profile.

Settings → Profiles creates (as a copy), renames, deletes and imports
profiles and chooses the default; the "Editing profile" menu at the top of the
settings window selects which profile the other tabs change. The tab bar,
title-bar theme, pane dimming and keys are shared by all profiles. iTerm2's
profiles are all imported the first time, and "Import from iTerm2" adds any
that are missing later.

In `~/.config/zero/config` the first profile is the lines at the top, and each
other profile is a section listing what differs from it:

```
default_profile = Default
font_size = 12

[profile Production]
background = #2a0f12
command = ssh prod
```

A new window opens just below and to the right of the current one, in the
focused session's directory (unless Settings → General says otherwise).
Closing the last window quits; settings apply to every window.

Find (Cmd+F) searches the focused pane's screen and scrollback as you type and
highlights every match. The `.*` button (or Ctrl+R in the find field) switches
to regular expressions, in Rust `regex` syntax. Lowercase queries ignore case; one with a capital
letter is exact. Return or Cmd+G steps back through older matches,
Shift+Return or Cmd+Shift+G forward; the current match is selected, so Cmd+C
copies it. Esc closes the bar; click the terminal to type there with the
highlights still showing.

Links: hold Cmd and point at a URL (`http`, `https`, `ftp`, `mailto`) to
underline it and see where it leads, and Cmd+click to open it. Hyperlinks that
programs emit explicitly (OSC 8) work the same way. A `file:` link is revealed
in Finder rather than opened; other schemes are shown but not opened.

File paths work the same way: Cmd+click the name of a file or folder that
exists (absolute, `~/…`, or relative to the session's current directory) to
open it. Surrounding quotes and brackets and a diff's `a/` or `b/` prefix are
ignored. See "Clickable file paths" for opening files in an editor at a line.

Mouse: drag to select (double-click for a word or more, see "Smart selection"; triple-click for a line), drag a divider to
resize splits, wheel to scroll. Hold Shift to select while an application has
mouse reporting on.

## Clickable file paths

Cmd+click a file name in any output to open it, at the line it points to.
Hold Cmd and point at it to see the full path and line first. Zero reads the
forms compilers, linters, test runners and search tools print:

| Output | Opens at |
|---|---|
| `src/main.rs:12` | line 12 |
| `src/main.rs:12:5: error` | line 12, column 5 |
| `src/main.rs:12:fn main()` (grep -n, ripgrep) | line 12 |
| `src/app.ts(12,5): error` (MSVC, TypeScript) | line 12, column 5 |
| `File "app.py", line 12, in f` (Python) | line 12 |

Only files that exist are links; relative paths are resolved against the
session's directory (shell integration keeps this right after `cd`, even over
`sudo`). Folders open in Finder.

What a file opens in is per profile, in Settings → Terminal → Clicked files,
or in the config file:

```
open_files_with = vscode
```

| `open_files_with` | Opens |
|---|---|
| `default` (the default) | the file's default application, without the line. Programs and executable scripts are shown in Finder, not run |
| `vscode`, `cursor`, `zed` | that editor, at the line and column |
| `sublime`, `textmate`, `bbedit`, `xcode` | that editor, at the line (and column where it takes one) |
| `command` | runs `open_files_command` in the background |
| `tab` | runs `open_files_command` in a new tab, for terminal editors |

`open_files_command` is run by your login shell in the session's directory.
`{file}`, `{line}`, `{column}` and `{dir}` (the file's folder) are filled in,
with the path already quoted, so don't put quotes around them. Left empty it
is `${VISUAL:-${EDITOR:-vi}} +{line} {file}`, which opens vim, neovim, nano,
emacs or micro at the line. For example:

```
open_files_with = tab
open_files_command = nvim +{line} {file}
```

The new tab is named after the file and closes when the editor quits. If an
editor app is missing, the file opens in its default application instead.

## Layout

| File | Role |
| --- | --- |
| `src/term.rs` | VT state machine: grid, scrollback, escape sequences |
| `src/render.rs` | wgpu pipeline, glyph atlas |
| `src/font.rs` | Glyph rasterization (Core Text on macOS, fontdue elsewhere) |
| `src/config.rs`, `src/theme.rs` | Settings, iTerm2 profile import, colour presets |
| `src/settings.rs` | Settings window (egui) |
| `src/keys.rs` | Rebindable shortcuts |
| `src/pty.rs` | PTY child process with reader/writer threads |
| `src/layout.rs` | Split-pane tree |
| `src/tabbar.rs` | Tab bar drawing and hit-testing |
| `src/commands.rs` | Command history: what is recorded, its file |
| `src/clock.rs` | Local time, for timestamps and the command history |
| `src/clips.rs` | Paste history and snippets: storage, file format, panel |
| `src/complete.rs` | Autocomplete: finding suggestions |
| `src/copymode.rs` | Copy mode: the cursor's motions and its selection |
| `src/arrange.rs` | Window arrangements: file format, save/restore panel |
| `src/badge.rs` | Badge formats and their variables |
| `src/passwords.rs` | Password manager: Keychain, authentication, panel |
| `src/api.rs` | Scripting API: socket server, protocol, `zero api` client |
| `src/replay.rs` | Instant replay: recording the screen, showing a frame |
| `src/session.rs` | Session restoration: what is kept on disk, and when |
| `src/scripting.rs` | Scripting API: what each method does, events |
| `src/statusbar.rs` | Status bar: components, system meters, drawing |
| `src/input.rs` | Key and mouse encoding |
| `src/main.rs` | Window, tabs, event handling |
| `src/snapshot.rs` | Headless PNG rendering |

## Settings

Cmd+, opens the settings window. Changes apply immediately and are saved to
`~/.config/zero/config` (plain `key = value` lines you can also edit by hand).

| Tab | What it controls |
| --- | --- |
| General | Command to run, working directory for new panes, arrangement to open at startup, copy on select, Option-as-Meta, iTerm2 import, reset |
| Appearance | Transparency, background blur and radius, margins, new-window size, badge, Minimal/Regular tab theme, tab bar visibility and position, status bar, inactive-pane dimming |
| Text | Font (any installed family), size, character and line spacing, bold/italic faces, anti-aliasing, font smoothing, built-in powerline glyphs, cursor shape and blink |
| Colors | Nine presets, foreground/background/bold/cursor/selection colours, the 16 ANSI colours, brighten bold, minimum contrast |
| Terminal | Scrollback lines, `TERM`, mouse reporting, alternate-screen scrolling, audible and visual bell |
| Keys | Every shortcut is rebindable (`cmd+shift+d`; several per action, separated by spaces) |

Without a config file, Zero starts from the default iTerm2 profile if iTerm2
is installed (font, size, colours, transparency, blur, spacing, cursor,
scrollback, bell and Option-key settings), otherwise from built-in defaults.

On macOS glyphs are rasterized by Core Text: Nerd Font icons work, missing
glyphs fall back to other installed fonts, and emoji render in colour.

## Not implemented

iTerm2's Python library itself: Zero's scripting API is its own, smaller
protocol (see "Scripting API"), so iTerm2 scripts do not run unchanged.
