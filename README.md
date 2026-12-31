<img src="assets/logo-128.png" width="96" alt="The logo of vBlub: a drop of water with a processor inside">

# vBlub

An emulator for Apple's PowerPC Macs, with a manager for several machines, written in Rust. It runs on x86-64 computers with
Linux, Windows or macOS (Intel Macs). The first Mac it emulates is a Power Mac G4.

**Status: beta of version 1.0.** It was only tried on a few computers so far, so reports are welcome, also about what works. Keep copies of
what matters to you. Packages are on the page [Releases](https://github.com/blub3/vBlub/releases); what was tried, and what is
known not to work, is in [the notes for this version](docs/RELEASE-1.0.md). Mac OS X 10.2 to 10.5, Mac OS 9.1 and Mac OS 9.2.2 install and start; Leopard,
Mac OS 9.1 and 9.2.2 were also tried on the internet. How fast it is depends on your computer: on a PC with a Ryzen 9 5950X
and an RTX 3080, Quake 3 in Mac OS 9.2.2 is fast enough to play; on an Intel Mac with two cores, vBlub is clearly slower than
a real G4. So far guests were tried on these two computers, the PC with Linux, and for a short time on a PC with Windows.

## What works

| Part | State |
|---|---|
| Mac OS X 10.5 Leopard | Installs, starts to its desktop in one to two minutes, sleeps, wakes, restarts and shuts down. Safari, TextEdit, Exposé and Dashboard were used by hand |
| Mac OS X 10.4 Tiger, 10.3 and 10.2 | Install and start to their desktops. They were used much less than Leopard |
| Mac OS 9.1 | Installs, starts and restarts, with the processor type 7400. While its QuickTime 4 plays a film of JPEG pictures, a program or the whole system can crash, in our trials with one film in about one of four runs. As far as we can see, it is a fault in QuickTime; we have not seen it in Mac OS 9.2.2. Films with Cinepak or Sorenson played to their end. A Cinepak film whose sound lies in tiny pieces beside the pictures, as ffmpeg writes it, crackles; laid out as Apple's tools do it, it is smooth |
| Mac OS 9.2.2 | Installs and starts; not tried with an installation disc of Apple yet. Now and then it is stuck for some minutes after the start, and we do not know why yet. It cannot sleep: it says that the case is open, and goes on. Suspend the machine instead |
| Processor | One G4 (7455 or 7400), translated to x86-64. An interpreter serves as the reference. Two processors are there for tests. They take turns, so nothing gets faster. With `--processors-run threads`, they run at the same time in Mac OS X without a graphics card. That is new, and in a long trial the disk of a guest stopped once for a reason that is not known, so turns are the safer way |
| Graphics | A simple card, or one of two Radeons whose 3D is drawn through Vulkan, with ATI's own drivers. **Radeon 9700:** in Leopard, Chess, Grapher, Cover Flow, Front Row and several screen savers are drawn right. **Radeon 9000 Pro:** for games in Mac OS 9.2.2, and it shows the desktops of Mac OS X 10.2, Tiger and Leopard right. Moving windows is slow on an older Mac, and quick on a PC with an RTX 3080. The monitor offers wide sizes up to 1920x1200, and 1720x720 and 2560x1080 |
| Games | Tried on the PC with the RTX 3080, and Quake 3 also on a PC with Windows. Mac OS 9.2.2 with the Radeon 9000: Quake 3 is played there, its demo runs at 51 to 60 pictures per second from 640x480 to 1600x1200; Unreal Tournament and Future Cop show their first level right, but were not played for long. With the Radeon 9700, 3D runs, but no bought game is really playable yet: see below |
| Sound | Leopard and Mac OS 9; a machine can be muted from the bar of the full screen. Long playback is untested |
| Full screen | A running machine can fill the display. Shortcuts, which can be changed, lead out of it, to the next running machine, and to a bar with the controls and graphs of the machine. Tried by hand on Linux Mint with X11, and on a Mac by script; not on Wayland |
| Game controllers | A controller of your computer presses keys in the machine, or the machine gets a gamepad of its own. Not tried with a real controller yet |
| Network | Closed by default. A machine can reach the internet, other machines, or only chosen ports of your computer; speeds like DSL or a modem are possible. You can forward ports of your computer to a machine and, with a switch that is off by default, open them to your home network |
| Files | A folder of your computer that machines can read over their network, with nothing to install in them. On Linux, you can also allow a machine to change the files there. That is off at first, counts for one machine and one folder, and keeps the old versions, which are no backup |
| Machines | Several at once, in groups; pause, suspend, linked and full clones, templates, pasted text, priorities. Snapshots keep open programs, too, and can be taken automatically |
| Disks | Growing disks, copies of `.dmg` and `.qcow2` images, a check for damage, and empty space given back. On macOS and Linux, a machine can read a real disk, such as one of an old Mac on a USB adapter; what it writes is thrown away. Tried with one USB stick on Linux, and with no real disk on macOS yet |
| Protection | On macOS and Linux, each machine is locked in: a guest that breaks out of it reaches only the files of that machine. **On Windows, your files are not closed off yet:** such a guest cannot start other programs (tested on Windows 10), but it reaches all files that you can open. A switch in the settings turns it off, in case an update of the system needs more than vBlub allows |
| From outside | A command line that also works while the window is open, and [a local interface for your own programs](docs/API.md). A machine's screen for VNC viewers on the same computer, off by default and always with a password |
| AI assistants | An assistant that supports MCP, such as Claude, can look at your machines, use mouse and keyboard, start and stop them, take snapshots and go back to them, change settings, put in discs, and create, copy and delete machines. Off by default; switches say what it may do with each machine, and a list shows what it did. Tried on Linux with a test program and once with Claude Code, which looked at Leopard, typed there and took a snapshot |

What is missing for games with the Radeon 9700, tried with Quake 3 on the same PC:

| Where | What happens |
|---|---|
| Mac OS 9.2.2 | Quake 3 finds no OpenGL, because the ATI drivers that were tried there do not know this card. Use the Radeon 9000 |
| Mac OS X 10.5 Leopard | It cannot run games for Mac OS 9, and no bought game for Mac OS X was tried. Chess, which comes with it, was drawn right for ten minutes |
| Tiger's Classic environment | Quake 3 is drawn right, but cannot be played. It never notices that a key is let go, so the player runs on. Key Caps, another program in Classic, does notice it |
| Mouse in Mac OS X | A game can turn the view only until the pointer is at the edge of the screen |
| Speed | 12 to 36 pictures per second in Quake 3's demo in Classic, on a PC that was busy with other work. How fast it is alone is not measured yet |

On Linux, a machine can get a USB stick or disk of your computer as a whole, and also write to it. Tried with one stick with FAT32, in
Leopard, on Linux Mint with Cinnamon. Not tried with Mac OS 9, another desktop or a disk. Other USB devices stay with your computer so far.

## Plans

- **1.0:** what the beta still shows.
- **Version 2.0:** a catalogue of Apple's Macs with the options they were sold with, those with a G4 and those with a G3 from the
  first iMac on. Those with a graphics chip by ATI on the board get that. Also a dark appearance, and starting a Mac from its
  old hard disk on an adapter.
- **Version 2.1:** the graphics chips by NVIDIA that other Macs had, if a trial shows that it is possible, and more of the real sound chips.
- **Version 2.2:** the Macs with a G5.
- **Version 2.3:** vBlub Tools, programs inside the guest: the resolution follows the window, a common clipboard, files by drag
  and drop, a clean shutdown, as far as each system allows it.
- **Version 2.4:** Voodoo cards by 3dfx, as far as they existed for Macs.
- **Version 2.5:** the older Macs with a 601, 603, 604 or early G3. They need the ROM of such a Mac, which you supply.
- **Version 3.0, an idea:** PCs, where you start with the processor.

## What you need

- A processor with AVX2, BMI2 and FMA (from about 2013 on). `--interpreter` runs without them, much slower.
- A firmware. [OpenBIOS](https://www.openbios.org) works; ready-made images come with QEMU as `pc-bios/openbios-ppc`.
- An installation disc as an image: a raw one (`.iso`, `.cdr`) or Apple's `.dmg`.
- For a Radeon: the ROM of a Mac version of the 9700 or 9000 Pro. Both need Vulkan, too. On a Mac this means MoltenVK.
- On Linux, a graphics driver with Vulkan: the window of `vblub-app` needs it for every machine.

Apple's licences allow Mac OS X only on computers of Apple, and Mac OS 9 only on those that Apple made or licensed. vBlub gives you no
right to use Mac OS. Check your licence and the law of your country first. Use only discs and ROMs of your own. Please do not ask for
discs, ROMs or serial numbers here, and post no links to them.

None of these are included. Put them into the folder `roms`, which git ignores. If iCloud syncs the project's
folder on your Mac, name it `roms.nosync` and make a link `roms` to it.

## Connect an AI assistant

Claude and other assistants that support MCP can work with your machines, as far as you allow it. Tried with Claude Code on Linux, not with the Claude app or others yet.

1. Open vBlub and leave it open. Only then, an assistant reaches your machines.
2. Under Settings, "AI assistants", switch on "AI assistants may use vBlub".
3. In the table below, switch on "May be used" for a machine.
4. Connect Claude Code: press "Copy for Claude Code" there, and enter that line in a terminal, once. After an installation on Linux, it is
   `claude mcp add --scope user vblub -- ~/.local/bin/vblub-manager assistant`, or the same with a longer path. For the Claude app and
   for others, the page has buttons, too.
5. Check it with `claude mcp list`. It connects even while everything is off, but then it may do nothing.
6. Start `claude` and ask: "Which machines are in vBlub?" To let it look at a machine, switch on "See the screen" in the first row
   of the table and for the machine, and start the machine.

What can go wrong: texts on the screen of a machine, such as a web page, can mislead an assistant into doing what you did not ask for. So
allow only what it needs, and take a snapshot before you allow "Mouse and keyboard".

## Building

Install Rust through [rustup](https://rustup.rs); it picks up the pinned version by itself. Linux also needs a C compiler,
`pkg-config` and the headers of ALSA and libudev (`build-essential`, `libasound2-dev` and `libudev-dev` in Debian,
Ubuntu and Mint). Then:

```sh
cargo build --release --workspace
cargo test --workspace
```

This makes three programs in `target/release`: `vblub-app` is the interface for several machines, `vblub-manager` does the same on the command
line, and `vblub` runs a single machine. The last two explain their options with `--help`. A fourth, `vblub-usb`, is a helper on Linux that hands over USB
sticks and disks. It only runs from `/usr/lib/vblub`, where an administrator puts it with `packages/usb-helper.sh`, so that no
other program can exchange it. `packages/make.py` makes an unsigned package for testing. The one for Linux has `install.py`, which installs, updates and removes vBlub for one user, without `sudo`.

## Running a single machine

The easiest way is the window: start `vblub-app` and choose "New machine". The program `vblub` shows what happens underneath. This
starts the installer of Leopard. Create an empty hard disk first, on a Mac with `mkfile -n 12g disk.img`,
elsewhere with `truncate -s 12G disk.img`:

```sh
target/release/vblub --firmware roms/openbios-ppc --memory 512 --dvd leopard.cdr --disk disk.img --nvram settings.nvram
```

`--nvram` keeps the machine's settings, such as the drive it starts from. After the installation, leave out `--dvd`.

| Option | Effect |
|---|---|
| `--gpu-rom FILE` | A Radeon instead of the simple card: the 9700 or the 9000 Pro, whichever the ROM belongs to. The screen stays empty until the system's own driver starts. `VBLUB_VULKAN` can name the Vulkan library, for example MoltenVK's |
| `--processor 7400` | For Mac OS 9.1, which does not know the newer 7455 |
| `--clock local` | For Mac OS 9, which expects the local time |
| `--start-from disc` | Starts from the disc this once, although a system is installed |
| `--network nat` | Lets the guest reach the internet |
| `--share FOLDER` | Lets the guest read this folder: `afp://10.0.2.4` in Mac OS X, 10.0.2.4 in the Chooser of Mac OS 9 |
| `--mac ADDRESS` | Address of the network card; give each machine its own |
| `--sound speakers` | Lets you hear the guest; `--sound-file FILE` writes a WAV file instead |
| `--no-window` | No screen; the firmware uses the terminal |

With Mac OS 9, click into the window to give it the mouse; Control+Option gives it back. A sleeping guest wakes up when you press a
key or a mouse button in its window. Messages in brackets name device registers that are not implemented.

## Contributing

[CONTRIBUTING.md](CONTRIBUTING.md) has the rules, above all on sources: no code under the GPL, and nothing by Apple, ATI or NVIDIA.

## Licence

Apache License 2.0, see [LICENSE](LICENSE). vBlub contains no Apple, ATI or 3dfx software; you supply your own.
vBlub contains some fonts under free licences; [THIRD-PARTY.md](THIRD-PARTY.md) and the page "Licences" in the
window name all parts by others. Large parts were written with the help of an AI, Claude by Anthropic; see [NOTICE](NOTICE).
Mac, Mac OS, Power Mac, Radeon and other names are trademarks of their owners. vBlub is an independent project, not made, supported or
approved by them.
The architecture is inspired by [Ptolemy](https://github.com/dadanobel/ptolemy); no code is taken from it.

Impressum: https://blub3.com/about/#impressum
