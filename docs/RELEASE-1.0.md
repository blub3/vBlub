# vBlub 1.0 beta

**This is a beta.** vBlub was only tried on the few computers named below. Keep copies of machines and files that matter to you, and please
report what does not work, and what does.

vBlub is an emulator for Apple's Power Mac G4, with a manager for several machines. It runs on PCs with
Linux or Windows and on Intel Macs.

It contains no software of Apple or ATI. You need an installation disc of your own as an image, and for 3D the ROM of a
graphics card of your own. Whether your licence allows Mac OS on your computer is yours to check: Apple's licences allow Mac OS X only on
computers of Apple, and Mac OS 9 only on those that Apple made or licensed.

## New in the second beta

- **Security:** a machine that somebody else prepared could use up all memory of the computer when it was started, and on Windows make
  it contact another computer as soon as vBlub showed the machine. Now nothing that such a machine names is looked at before you
  have accepted it. Guests with a Radeon can no longer hold vBlub up for a long time or hand the graphics driver impossible sizes.
- Mac OS X 10.3 no longer keeps a whole processor of the computer busy while it does nothing.
- Large textures no longer hold up the whole machine.
- On Windows, a machine no longer loses about one of 1800 connections right after opening it.
- A machine whose system has just switched itself off is no longer called unsaved.

## What it does

- **Machines:** several at once, in groups; pause, suspend, linked and full clones, templates, and snapshots that keep open programs, too.
- **Two graphics cards:** a simple one, or a Radeon 9700 or 9000 Pro whose 3D is drawn through Vulkan.
- **Sound, and a network** that is closed by default. A machine can reach the internet, other machines, or chosen ports of your computer.
- **Files:** a folder of your computer that machines can read, and on Linux also change if you allow it, with nothing to install in them.
- **Disks:** they grow as they are filled, can be checked, and give back empty space. `.dmg` and `.qcow2` images can be copied into a machine.
- **Real disks, only on Linux and macOS:** a machine can read one, such as the disk of an old Mac on an adapter. What it writes is thrown away.
- **Full screen,** shortcuts that you can change, and game controllers.
- **Protection, only on Linux and macOS:** each machine is locked in, so that a guest that breaks out reaches only its own files.
- **From outside:** a command line, a local interface for your own programs, the screen for VNC viewers, and a server for AI assistants. The last two are off by default.

## What you need

| | |
|---|---|
| Processor | x86-64 with AVX2, BMI2 and FMA, from about 2013 on |
| Linux | glibc 2.35 or newer, ALSA, udev, and a graphics driver with Vulkan |
| macOS | An Intel Mac with macOS 12 or newer. Vulkan is in the package |
| Windows | 64 bits; for a Radeon, a graphics driver with Vulkan |
| For a machine | An installation disc as an image (`.iso`, `.cdr` or `.dmg`), 256 MB (Mac OS 9) to 1 GB (Leopard) of memory, and room for its disk |
| For 3D | The ROM of a Mac version of the Radeon 9700 (Mac OS X) or 9000 Pro (Mac OS 9) |

The firmware for new machines, OpenBIOS, is in the package, with its licence and source.

## What was tried, and where

**Your computer**

| System | What was tried |
|---|---|
| Linux | One PC with Linux Mint, X11 and a graphics card of NVIDIA. Used by hand there, and hundreds of starts by script. In a room with the files of Ubuntu 22.04 (glibc 2.35), without a graphics card: installing, removing, the window, and a machine up to its firmware. Not tried: Wayland, cards of AMD and Intel, other distributions |
| macOS | One MacBook with two cores and macOS 13. Used by hand until 27 December 2026. On 29 December, all automatic tests ran there, the drawing on its graphics chip, too, and the package was built. The same day, Leopard was used there by hand with the Radeon 9700: moving windows, also with thousands of colours, TextEdit, pausing, suspending, shutting down |
| Windows | One PC, by hand on 28 and 29 December 2026: the window, a machine with Mac OS 9.2.2, keyboard and sound worked, and Quake 3 with the Radeon 9000 Pro was played there. Over Remote Desktop, the mouse stopped at the edge of the screen; repaired, and tried again there with Remmina on the desktop and in Quake 3. The automatic tests pass. Not tried: installing a system |

**Systems in the machine**

| System | What was tried |
|---|---|
| Mac OS X 10.5 Leopard | The most by far: installing, starting, sleep, restart, Safari, TextEdit, sound, network, shared folder, Chess and other programs with 3D |
| Mac OS X 10.4 Tiger | Installing, the update to 10.4.11, the desktop with both Radeons |
| Mac OS X 10.2 and 10.3 | Installing and the desktop. Not sound and network of 10.3 |
| Mac OS 9.1 | Installing, starting, sound alerts, network. Needs the processor 7400 |
| Mac OS 9.2.2 | Starting, network, shared folder, and Quake 3 with the Radeon 9000 Pro. Not tried with an installation disc of Apple yet |

Which games were tried stands in [README.md](../README.md).

**Tried only with made-up devices or test programs:** game controllers. An AI assistant was tried once, Claude Code on Linux. The screen for VNC viewers was used from Linux with Remmina and
from a Mac with its own viewer. Reading a real disk was tried with one USB stick on Linux, never on macOS.

**Giving a USB stick to a machine** was tried by hand on 29 December 2026 with one stick with FAT32, in Leopard, on Linux Mint with Cinnamon.
Reading and writing were right, also after restarts of the machine, after pulling the stick out, and after vBlub was ended by force while
Leopard wrote. Not tried: another desktop, Mac OS 9, and a disk.

## Known limits

- vBlub is clearly slower than a real G4 on an older computer. The window shows whether yours keeps up.
- A machine has one processor. Two are there for tests on the command line only.
- Only on Linux can a machine get a USB device of your computer, and only a stick or a disk. An administrator installs a helper for that
  once, and each handing over needs a password. Printers, readers for cards, game controllers and everything else stay with your computer.
  A reader for cards with one slot can look like a stick to vBlub.
- Only on Linux can a machine also change files in the shared folder, after you allow it. On Windows and macOS it can only read them.
- On Windows, machines are not locked in, and they cannot read real disks.
- Mac OS 9.2.2 now and then stands still for some minutes after its start. The cause is not known.
- A program in a machine that was suspended during a download may wait for ever when the machine continues. Start the download again.
- The clock in the machine falls behind while it is paused or suspended. In Leopard, sleep and waking set it right.
- "Shut down" makes the system ask on its screen; it does not shut down by itself.
- The packages are not signed. macOS refuses vBlub at first and Windows may warn; the file "READ ME.txt" says how to allow it on macOS.
- Settings and machines of this version may not open in older ones.

## Installing

Unpack the package and read "READ ME.txt" in it. On Linux, `./install.py` installs vBlub for you alone, without a password. On macOS and
Windows, there is nothing to install: start `vBlub.app` or `vblub-app.exe`.

The file `SHA256SUMS` beside the packages has their checksums.

## How to report a problem

Open an issue on [GitHub](https://github.com/blub3/vBlub/issues). These help most:

1. What you did, what you expected, and what happened.
2. The report from Settings, "About", "Save report...". It has no names, folders or addresses in it. Look at it before you add it; vBlub sends nothing by itself.
3. The system in the machine, and whether it happens again after a restart.

Please attach no system software, ROMs, disk images or serial numbers. Pictures of the screen can show private things, so look at them first.
If you found a way for a guest to get out of its machine, please do not write it into a public issue.
Use "Report a vulnerability" on the page [Security](https://github.com/blub3/vBlub/security) instead; only the project sees that.
