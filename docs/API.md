# The local API

Other programs of yours can use the machines of an open vBlub window: list, start and stop them, type into them, look at their
screens, and hear what happens. `vblub-manager` does its work in the same way.

**Not stable before version 1.0.** Until then, every version of vBlub may change anything here. See
[What may change](#what-may-change).

A test compares this document with the program: every line in a `json` block is real, and no request, answer or event is missing.

## In short

- A Unix socket in a folder that only you can open, on Windows, too. There is no network port, and no password.
- Each message is one line with one JSON object in UTF-8.
- You send requests with a number. Each gets exactly one answer with the same number.
- Events come in between, once you ask for them.

A short conversation, where the lines with `request` are yours:

```json
{"id":1,"request":"hello","protocol":1,"program":"my-script 1.0","for":"person"}
{"id":1,"answer":"hello","protocol":1,"program":"1.0.0-beta.2","library":"/home/me/vBlub","starts":true}
{"id":2,"request":"follow"}
{"id":2,"answer":"done"}
{"id":3,"request":"start","machine":"tiger"}
{"machine":"tiger","event":"begun","name":"Tiger","discarded":false}
{"machine":"tiger","event":"state","state":"running"}
{"id":3,"answer":"done"}
```

## Finding vBlub

| System | Folder |
|---|---|
| Linux | `$XDG_DATA_HOME/vblub/api`, or `~/.local/share/vblub/api` without that variable |
| macOS | `~/Library/Application Support/vBlub/api` |
| Windows | `%LOCALAPPDATA%\vBlub\api` |

Each program that holds machines has a socket there with a random name, such as `7c01a9f2.sock`. There can be several: the window, and
each `vblub-manager` that was asked to start machines. Connect with all of them and ask each which machines it has. If a connection is
refused, that program has crashed, and you can skip its file. The files `.alive` and `lock` belong to vBlub; leave them alone.

If your home folder has a very long path, the path of the socket can be too long for the system. Then the window says that other
programs cannot use its machines.

## Who may connect

Only your own programs, and those of an administrator. On Linux and macOS the folder has the rights `0700` and the socket `0600`; vBlub
refuses to use a folder that belongs to somebody else or that others can open. On Linux it also asks the system who is calling. On
Windows, the rights that the folder inherits decide. Before you send anything, it is a good idea to check the folder in the same way.

The API gives a program no more than it has already: whoever can open the folder can also change the files of your machines.

## Lines and limits

| What | Limit | Beyond it |
|---|---|---|
| A line, without its end | 65536 bytes | The error `too-long` without a number. The connection goes on, unless it was the first line |
| Time until `hello` | 5 seconds | An error, and the connection ends |
| Programs connected with one vBlub | 16 | An error without a number, and the connection ends |
| Your requests without an answer | 32 | vBlub reads no more from you until one is answered |
| What waits until you read it | 1 MB, and one picture | The connection ends |

- `id` is a whole number from 0 up. You choose it. vBlub does not check whether you use one twice.
- Answers can come in another order than your requests, with events in between.
- A line only counts with its end, `\n`.
- **Always read.** vBlub never waits for you. Of the events `usage` and `picture-size`, only the last one of each machine waits;
  everything else adds up to the limit. Machines and other programs notice nothing if you lose the connection.
- When your connection ends, vBlub releases the keys and buttons that you held, and stops a text that you had it type. Everything else
  that you began goes on.

## Greeting and versions

**`hello`** comes first, and once.

```json
{"id":1,"request":"hello","protocol":1,"program":"my-script 1.0","for":"person"}
```

| Field | Meaning |
|---|---|
| `protocol` | The version of this protocol that you know: 1 |
| `program` | Your name and version, for people |
| `for` | `person`, or `assistant` if an AI assistant decides what your program does |

```json
{"id":1,"answer":"hello","protocol":1,"program":"1.0.0-beta.2","library":"/home/me/vBlub","starts":true}
```

| Field | Meaning |
|---|---|
| `program` | The version of vBlub |
| `library` | The folder with the machines. Missing for assistants |
| `starts` | Whether it also starts machines for you. The window does; `vblub-manager` does not |

If vBlub has another protocol, it says so and ends the connection:

```json
{"id":1,"answer":"error","kind":"invalid","message":"this is another version of vBlub (protocol 1, not 2)"}
```

An assistant may do only what the person has switched on in vBlub: for all machines, and for each machine alone. At first, everything
is off, and `hello` is refused. A switch counts at once, also for keys that you hold and a text that is being typed. Whatever is not
allowed has the error `not-allowed`, which says why:

```json
{"id":5,"answer":"error","kind":"not-allowed","message":"\"Mouse and keyboard\" is off for this machine; the person can change that on its page, under \"AI assistants\""}
```

What else is different for an assistant:

- It names one machine with `follow`, and hears only `state`, `ended`, `closing`, `going-on`, and `typed` for its own texts.
- `serial`, `mute`, `look-again` and `change-disc` with a path are never allowed. `stop-typing` stops only its own text.
- Machines that are off for assistants are only a number in `all-machines`. A request for one has the same error as for one that does
  not exist. A known limit: two machines cannot have the same name, so an assistant that may create, copy or rename machines can find out
  that a name is taken.
- `snapshot` and `go-back` need the switch "Snapshots"; `change-settings`, `discs` and `insert-disc` need "Settings and discs".
- `go-back` to a snapshot that puts another disc into the drive also needs "Settings and discs", and the disc has to be in the
  folder of discs and ROMs. Otherwise only the person can go back to it.
- If a machine gets an automatic snapshot at each start: after a start by the person, the first start by an assistant gets one, and
  then at most one a day.
  `describe` leaves out what the switches do not allow. To `open` ports, or to change those of a machine that is open, needs the
  switches for the home network, too.
- `delete-machine` needs the switch "Delete". `create-machine`, `copy-machine` and `empty-trash` need their own switches in the settings
  of vBlub, and the internet or a disc for a new machine also needs "Settings and discs".
- Assistants can have 20 machines that they made at a time, and make none with less than 10 GB free. The person has to allow such a
  machine first, unless "Do everything with machines that they create" is on. A copy never allows them more of "See the screen", "Mouse
  and keyboard" and "Settings and discs" by itself than the original did.
- The last 10 places for snapshots are for the person, so `snapshot` and `go-back` fail before.
- It gets no paths, and errors have "(a file)" instead.
- In `machines`, `usage` is missing and `picture` is 0 without the switch "See the screen", and `openness` is always `private`
  without "Settings and discs".
- They hear nothing of real disks. While something is wrong with one, their `resume` fails and does not look at the disk again, because that
  can ask the person for a password. Errors do not name the disk.
- `start` is never allowed for a machine that reads a real disk of this computer. Only the person starts it, because the system can ask
  for a password then.
- The person has a list of what assistants did. If it cannot be written, nothing is allowed.
- For Claude and others, `vblub-manager assistant` is a server for the Model Context Protocol. It uses this API.

Nobody checks whether `for` is true. Please say the truth anyway: it is how people keep control over what assistants do.

## Requests

`machine` is the name of the machine's folder, not the name that people see. It stays the same if somebody renames the machine. Where
nothing else is said, the answer is `done`:

```json
{"id":2,"answer":"done"}
```

### Without a machine

**`machines`** lists those that are on, or being started, in this vBlub.

```json
{"id":2,"request":"machines"}
{"id":2,"answer":"machines","machines":[{"machine":"tiger","name":"Tiger","state":"running","usage":{"processor":35,"screen":2,"disks":120000,"network":0,"speed":100,"busy":30},"openness":"private","muted":false,"real-disk":"there","picture":[1024,768],"relative":false}]}
```

| Field | Meaning |
|---|---|
| `machine`, `name` | The name of its folder, and the one for people |
| `state` | See the event `state`. Missing while it starts |
| `usage` | See the event `usage`. Missing until it was measured, and while the machine does not run |
| `openness` | See the event `openness` |
| `muted` | Whether you do not hear it. Missing if it does not use the speakers, and for assistants |
| `real-disk` | See the event `real-disk`. Missing if it has none, and for assistants |
| `picture` | Width and height of the screen, both 0 if it is off |
| `relative` | See the event `pointer-kind` |

**`all-machines`** lists all machines of the library, also those that are off.

```json
{"id":3,"request":"all-machines"}
{"id":3,"answer":"all-machines","machines":[{"machine":"tiger","name":"Tiger","system":"mac-os-x","condition":"off","template":false,"may":[]}],"others":0}
```

| Field | Meaning |
|---|---|
| `machine`, `name` | The name of its folder, and the one for people |
| `system` | What the person said is installed |
| `condition` | `off`, `saved` if it continues where it was, or `in-use` |
| `template` | Whether it is only there to be copied. It cannot start |
| `may` | What an assistant may do with it: `see`, `use`, `power`, `snapshots`, `settings`, `delete`. Empty for a person, who may do everything |
| `others` | How many are missing here, because their settings are damaged or an assistant may not use them |

**`follow`** sends you all events from now on: those of one machine, or of all machines without a name. The machine need not be on yet.
There is no way back except to end the connection. At most 256 machines by name.

```json
{"id":3,"request":"follow"}
{"id":3,"request":"follow","machine":"tiger"}
```

**`look-again`** says that you changed files of the library, so that the window shows them.

```json
{"id":4,"request":"look-again"}
```

### On and off

**`start`** starts a machine, or continues it if it was suspended. The answer comes when that has worked or failed. With `"from":"disc"`,
it starts from its CD or DVD this time. That needs a disc in the drive, and is not possible for a machine that was suspended.

```json
{"id":5,"request":"start","machine":"tiger"}
{"id":5,"request":"start","machine":"tiger","from":"disc"}
```

**`pause`** and **`resume`** stop the time of the machine and let it go on.

```json
{"id":6,"request":"pause","machine":"tiger"}
{"id":7,"request":"resume","machine":"tiger"}
```

**`suspend`** saves the machine and switches it off. `start` continues it later.

```json
{"id":8,"request":"suspend","machine":"tiger"}
```

**`shut-down`** presses the power button of the keyboard once. Most systems then ask on their screen what to do. So `done` does not mean
that the machine is off; wait for the event `ended`.

```json
{"id":9,"request":"shut-down","machine":"tiger"}
```

**`reset`** and **`power-off`** are like the reset button and the power cable. **What the guest has not written to its disk is lost.** The
window tells the person there that another program did it.

```json
{"id":10,"request":"reset","machine":"tiger"}
{"id":11,"request":"power-off","machine":"tiger"}
```

### Snapshots

**`snapshot`** takes a snapshot, with the memory if the machine is on or suspended. A machine that is on stands still meanwhile, and its
connections to other computers break.

```json
{"id":12,"request":"snapshot","machine":"tiger","name":"Before the update"}
```

**`go-back`** gives a machine that is off or suspended the disks of a snapshot, and its memory if it has it; then the machine is suspended.
What it had before is kept as another snapshot.

```json
{"id":13,"request":"go-back","machine":"tiger","snapshot":"Before the update"}
{"id":13,"answer":"went-back","changed":true,"kept":"Before going back to Before the update","only-disks":false}
```

| Field | Meaning |
|---|---|
| `changed` | Whether anything was different |
| `kept` | The name of that other snapshot. Missing if there was one like that already |
| `only-disks` | Whether the memory could not be used, for example by a newer version of vBlub. Then the machine is off |

### Settings and discs

`change-settings`, and all others here and above for a machine that is off, need a vBlub that starts machines for you; see `starts`.

**`describe`** says how a machine is set up, and which snapshots it has, from the oldest to the newest.

```json
{"id":14,"request":"describe","machine":"tiger"}
{"id":14,"answer":"description","settings":{"name":"Tiger","system":"mac-os-x","locked":false,"memory":512,"processor":"7455","network":"nat","forwards":[{"here":8080,"machine":80}],"open":false,"disk":21474836480,"disc":"tools.iso"},"snapshots":[{"name":"Before the update","time":1766750400,"has-memory":true,"is-automatic":false}]}
```

| Field | Meaning |
|---|---|
| `locked` | Whether the person has to unlock it before anything can change |
| `memory` | In megabytes |
| `processor` | `7455` or `7400` |
| `network` | `none`, `isolated`, `nat` for the internet, `between` machines, or `host` for this computer |
| `forwards`, `open` | Ports of this computer that lead to ports of the machine, and whether they are meant for the home network, too |
| `disk`, `second-disk` | The size in bytes. Missing without this disk, or if nobody can read it now |
| `disc` | The name of the file in the drive, without its folder. Missing if the drive is empty |
| `time` | In seconds since 1970 |
| `has-memory` | Whether the machine goes on exactly there |
| `is-automatic` | Whether nobody asked for the snapshot by its name. Automatic ones can go by themselves |

**`change-settings`** changes a machine that is off. A suspended one can only get another name. Everything that you leave out stays
as it is, and an unknown field is an error.

```json
{"id":15,"request":"change-settings","machine":"tiger","name":"Tiger 2","memory":1024,"processor":"7400"}
{"id":16,"request":"change-settings","machine":"tiger","internet":true,"forwards":[{"here":8080,"machine":80}],"open":false}
{"id":17,"request":"change-settings","machine":"tiger","disk":40,"second-disk":10}
```

| Field | Meaning |
|---|---|
| `internet` | `nat` if true, and `isolated` if false. Refused for the other networks, and if the machine reads a folder or a disk of this computer and would come to the internet by it |
| `forwards` | All forwarded ports, instead of those that there are. They need the internet. An empty list also closes them for the home network |
| `open` | Whether other computers in the home network can use the ports, if vBlub allows that at all |
| `disk`, `second-disk` | The new size in GB, which has to be larger. Without this disk, the machine gets an empty one of this size |

If a disk fails, the other changes can be done already; the error says so.

**`discs`** lists the images of CDs and DVDs that are directly in the folder of discs and ROMs that the person chose in the settings of
vBlub. `others` says how many did not fit into the answer. **`insert-disc`** puts one of them into the drive, whether the machine is on
or off. Without a name, the drive gets empty. It fails while the guest uses the disc.

```json
{"id":18,"request":"discs","machine":"tiger"}
{"id":18,"answer":"discs","discs":[{"name":"tools.iso","bytes":681574400}],"others":0}
{"id":19,"request":"insert-disc","machine":"tiger","name":"tools.iso"}
```

**`change-disc`** puts any image into the drive of a machine that is on. The path has to be absolute. Without a path, the drive gets
empty.

```json
{"id":20,"request":"change-disc","machine":"tiger","path":"/home/me/discs/tools.iso"}
```

### New machines and the trash

These need a vBlub that starts machines for you, too. The first and the last one are about no machine that there is, so they have no
`machine`.

**`create-machine`** makes a machine with an empty hard disk. **`copy-machine`** makes one with the disks and settings of another one,
which has to be off and not suspended. The copy gets no forwarded ports, and no folder or disk of this computer. The answer has the name
of the new folder.

```json
{"id":21,"request":"create-machine","name":"Old games","system":"mac-os-9","memory":512,"internet":true,"disk":20,"disc":"tools.iso"}
{"id":21,"answer":"created","machine":"old-games"}
{"id":22,"request":"copy-machine","machine":"tiger","name":"Tiger to try things"}
```

| Field | Meaning |
|---|---|
| `system` | `mac-os-x`, `mac-os-9` or `other` |
| `memory`, `processor`, `disk` | As for `change-settings`. Without them, the machine gets what suits the system |
| `internet` | `nat` if true, and otherwise `isolated` |
| `disc` | The name of one of `discs` |

**`delete-machine`** moves a machine that is off to the trash, unless its settings are locked. **`empty-trash`** destroys everything in the
trash for good. `count` is how many things you believe are in there. If that is wrong, nothing happens, and the error says how many
there are.

```json
{"id":23,"request":"delete-machine","machine":"tiger"}
{"id":24,"request":"empty-trash","count":1}
```

### Keyboard, mouse and text

These need a machine that runs. For `key` and the requests for the mouse, `done` only says that the machine's process was sent them, not
that the guest has reacted.

**`key`** presses or releases a key. `usage` is its number on the keyboard page of the USB usage tables, 4 for A. Whatever you press, you
also have to release. **`release-keys`** releases all keys and buttons that you hold, but not those of others.

```json
{"id":25,"request":"key","machine":"tiger","usage":4,"pressed":true}
{"id":26,"request":"key","machine":"tiger","usage":4,"pressed":false}
{"id":27,"request":"release-keys","machine":"tiger"}
```

**`move-pointer`** puts the pointer at a place, from 0 at the left and upper edge to 32767 at the others. Some systems, such as Mac OS 9,
only know mice that move; `relative` is true for them. Use **`move-pointer-by`** there, to the right and down. How far the pointer
goes is up to the guest.

```json
{"id":28,"request":"move-pointer","machine":"tiger","x":16384,"y":16384}
{"id":29,"request":"move-pointer-by","machine":"nine","x":10,"y":-5}
```

**`pointer-button`** presses or releases a button: 0 is the left one, 1 the right one, 2 the middle one. **`scroll`** turns the wheel, up
with positive steps, from -128 to 127.

```json
{"id":30,"request":"pointer-button","machine":"tiger","button":0,"pressed":true}
{"id":31,"request":"pointer-button","machine":"tiger","button":0,"pressed":false}
{"id":32,"request":"scroll","machine":"tiger","steps":-3}
```

**`type`** types a text, key by key. `layout` is the keyboard that is set up in the guest, `us` or `german`. A text with characters that
this keyboard does not have is refused, and so is one of more than 6500 keys. The answer comes when typing has begun, and the event
`typed` at the end. **`stop-typing`** ends it earlier.

```json
{"id":33,"request":"type","machine":"tiger","text":"Hello\n","layout":"us"}
{"id":34,"request":"stop-typing","machine":"tiger"}
```

### Everything else

**`picture`** is what is on the screen now. The line of the answer is followed at once by so many `bytes`, which are no line: red, green
and blue of each pixel, one byte each, row by row from the top. The next line begins right after them. You get one picture at a time;
until you have read it, the next request for one is refused. While the screen is off, there is none, and the answer is an error.

```json
{"id":35,"request":"picture","machine":"tiger"}
{"id":35,"answer":"picture","width":1024,"height":768,"bytes":2359296}
```

This is the only way to the screen. The file through which the window gets its pictures is not open to other programs.

**`mute`** makes the speakers silent for this machine, or not. The guest does not notice it. It counts until the machine is switched off
or suspended, and is an error for a machine that does not use the speakers.

```json
{"id":36,"request":"mute","machine":"tiger","muted":true}
```

**`go-on-without-real-disk`** is for a machine that stands still because its real disk is missing or not usable; see the event `real-disk`.
From then on, every access of the guest to it fails, and the machine goes on if it ran before. It cannot be suspended after that. What the guest does then can damage its own
files on that disk, but never the disk itself.

```json
{"id":37,"request":"go-on-without-real-disk","machine":"tiger"}
```

**`serial`** sends text to the first serial port. Each character is one byte, so none can be above U+00FF.

```json
{"id":38,"request":"serial","machine":"tiger","text":"boot\r"}
```

## Events

They come only after `follow`. Those with a machine are about this one.

**`begun`**: the machine is being started. `discarded` says whether changes of the last time were discarded now, for a machine that is set
up to forget them.

```json
{"machine":"tiger","event":"begun","name":"Tiger","discarded":false}
```

**`state`** is `running`, `paused`, `off` or `failed`. The last one means that the processor stopped because of an error.

```json
{"machine":"tiger","event":"state","state":"running"}
```

**`ended`**: vBlub does not hold the machine any more, and it can be started again. If something went wrong, `problem` says what.

```json
{"machine":"tiger","event":"ended"}
{"machine":"tiger","event":"ended","problem":"the machine's process ended"}
```

**`restarted`**: the guest started the machine again.

```json
{"machine":"tiger","event":"restarted"}
```

**`usage`** comes at most once a second while the machine runs, and only if something changed. `processor` and `screen` are percent of one
core of your computer, `disks` and `network` bytes per second. `speed` is percent of full speed, and `busy` percent of the time in which the
guest had something to do; both can be missing.

```json
{"machine":"tiger","event":"usage","processor":35,"screen":2,"disks":120000,"network":0,"speed":100,"busy":30}
```

**`picture-size`**: the screen has another size now. Both are 0 if it is off.

```json
{"machine":"tiger","event":"picture-size","width":1024,"height":768}
```

**`pointer-kind`**: which kind of mouse the guest understands, see `move-pointer`.

```json
{"machine":"nine","event":"pointer-kind","relative":true}
```

**`typed`**: a text of `type` has come to its end. `left` keys of it were not typed, because somebody stopped it or pressed a key.

```json
{"machine":"tiger","event":"typed","left":0}
```

**`serial`**: what the guest sent to a serial port, 0 or 1.

```json
{"machine":"tiger","event":"serial","port":0,"text":"login: "}
```

**`muted`** comes at the start of a machine that uses the speakers, and at each change.

```json
{"machine":"tiger","event":"muted","muted":true}
```

**`disc-changed`**: another disc is in the drive, or none.

```json
{"machine":"tiger","event":"disc-changed"}
```

**`real-disk`** comes at the start of a machine that reads a disk of your computer, and at each change. `disk` is the name and size of the
disk for people. The name comes from the disk itself, so do not trust it. `message` says more, and can be missing.

```json
{"machine":"tiger","event":"real-disk","state":"there","disk":"Old Disk (40.0 GB)"}
{"machine":"tiger","event":"real-disk","state":"missing","disk":"Old Disk (40.0 GB)"}
{"machine":"tiger","event":"real-disk","state":"mounted","disk":"Old Disk (40.0 GB)","message":"/Volumes/Old"}
```

| State | Meaning |
|---|---|
| `there` | The machine uses it |
| `missing` | It is pulled out. Plug it in again |
| `mounted` | Your computer uses it itself, although vBlub refuses that. Unmount it, but leave it plugged in |
| `opening` | It is back, or one that looks like it. Your system may be asking for a password |
| `changed` | A disk is there, but not with the contents that the guest knows |
| `given-up` | Somebody sent `go-on-without-real-disk` |

In `missing`, `mounted`, `opening` and `changed`, the machine is paused, and the guest does not know why. With the right disk, it goes on by
itself if it ran before. `resume` then means to look at the disk again, for example after somebody cancelled the question for the password;
its answer comes when that has worked or failed. `reset`, `suspend` and `snapshot` fail meanwhile; `power-off` always works. vBlub opens the
disk by itself only once each time that somebody pulled it out and plugged it in, so nobody is asked for a password again and again.

After `changed`, the machine never goes on with the new contents. Either the disk with the old ones comes back, or there are two ways:
`go-on-without-real-disk` and `power-off`.

In `given-up`, `suspend` and `snapshot` fail until the machine is switched off. Shut it down in the guest, or use `power-off`.

**`openness`** says whether your home network reaches the machine: `private` if its settings do not ask for it, `closed` if they do but
vBlub does not allow it, `open`, or `still-open` with a reason if closing failed.

```json
{"machine":"tiger","event":"openness","openness":"open"}
{"machine":"tiger","event":"openness","openness":{"still-open":"the machine does not answer"}}
```

**`error`**: something went wrong that nobody waits for an answer to. The message is for people. If a disk image cannot grow because its
volume is full, the machine is `paused`, too, and the message says which file it is. The guest does not notice that. After somebody has made
room, `resume` writes the same data again.

```json
{"machine":"tiger","event":"error","message":"no automatic snapshot: the disk is full"}
```

**`closing`** has no machine. The window is closing: all machines are being saved, and requests are refused. Then the connection ends.
**`going-on`** says that somebody cancelled it.

```json
{"event":"closing"}
{"event":"going-on"}
```

## Errors

An error is an answer. `message` is for people and can change at any time; decide by `kind`.

```json
{"id":38,"answer":"error","kind":"not-here","message":"this program does not have the machine \"tiger\""}
{"id":null,"answer":"error","kind":"malformed","message":"\"id\" is not a number from 0 up"}
```

| Kind | Meaning |
|---|---|
| `malformed` | No JSON object with a number and a request. If the number could not be read, `id` is `null` |
| `too-long` | The line is too long |
| `unknown-request` | This version does not know the request |
| `invalid` | A field is missing or has an impossible value |
| `not-now` | Not at this moment: the machine does not run or is on already, or vBlub is closing |
| `not-here` | This vBlub does not hold the machine, or it has just ended |
| `not-allowed` | You may not do this |
| `failed` | It was tried and did not work |

## Machines that are off

`all-machines` lists them, and `start` starts them. They are the folders in `machines` inside the `library` that `hello` names; each has a
file `machine.json`. Their files are not part of this API. To create, copy or delete machines, or for settings that `change-settings`
does not have, use `vblub-manager`.

## An example in Python

It lists the machines, starts one, and waits until it runs. It needs Python 3 and nothing else. It is written for
Linux and macOS; on Windows, `socket` of Python may have no Unix sockets.

```python
"""start.py [MACHINE]: lists the machines of an open vBlub window, and starts one."""
import json, os, socket, sys
from pathlib import Path

if sys.platform == "darwin":
    folder = Path.home() / "Library/Application Support/vBlub"
else:
    folder = Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "vblub"


class VBlub:
    def __init__(self, path):
        self.socket = socket.socket(socket.AF_UNIX)
        self.socket.connect(str(path))
        self.lines = self.socket.makefile("rb")
        self.number = 0
        self.states = {}
        self.about = self.ask("hello", protocol=1, program="start.py", **{"for": "person"})

    def read(self):
        """Returns the next message, and remembers the states of machines."""
        line = self.lines.readline()
        if not line.endswith(b"\n"):
            sys.exit("vBlub has ended the connection")
        message = json.loads(line)
        if message.get("event") == "state":
            self.states[message["machine"]] = message["state"]
        elif message.get("event") == "ended":
            self.states.pop(message["machine"], None)
        return message

    def ask(self, request, **fields):
        """Sends a request and waits for its answer."""
        self.number += 1
        line = json.dumps({"id": self.number, "request": request, **fields})
        self.socket.sendall(line.encode() + b"\n")
        while True:
            message = self.read()
            # Without a number, it is about the connection.
            if "answer" in message and message["id"] in (self.number, None):
                if message["answer"] == "error":
                    sys.exit(f"{request}: {message['message']}")
                return message


def find_window():
    for path in sorted((folder / "api").glob("*.sock")):
        try:
            vblub = VBlub(path)
        except (ConnectionRefusedError, FileNotFoundError):
            continue  # It has crashed, or has just ended.
        if vblub.about["starts"]:
            return vblub
    sys.exit("Open vBlub first")


vblub = find_window()
on = {one["machine"]: one.get("state", "starting") for one in vblub.ask("machines")["machines"]}
for file in sorted(Path(vblub.about["library"], "machines").glob("*/machine.json")):
    name = file.parent.name
    print(f"{name}: {on.get(name, 'off')}")

if len(sys.argv) > 1:
    name = sys.argv[1]
    vblub.ask("follow", machine=name)
    vblub.ask("start", machine=name)
    # "state" comes before the answer to "start".
    while vblub.states.get(name) != "running":
        if vblub.states.get(name) != "paused":
            sys.exit(f"{name} has ended again")
        vblub.read()
    print(f"{name} runs")
```

## What may change

Before version 1.0: everything, without notice. The number `protocol` is raised when an older program would misunderstand something.

So that your program survives small changes, also within one protocol:

- Skip events, answers and states that you do not know.
- Ignore fields that you do not know. vBlub does the same with yours.
- Expect values that you do not know. Other Macs, and one day perhaps other kinds of computers, can bring new ones for `system` and `processor`, and more fields for a machine. Show such a machine by its name, and do not refuse the others because of it.
- Do not depend on the order of fields, on the text of a `message`, or on the names of the sockets.
- Do not take a missing field for an error if this document says that it can be missing.
