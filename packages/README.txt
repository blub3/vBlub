vBlub, an emulator for Power Macs with a G4

Beta of version 1.0. This package is not signed.

Start     macOS: vBlub.app. If macOS refuses, allow it once in System
          Settings, "Privacy & Security" (in macOS 12: System Preferences,
          "Security & Privacy"). The other two programs are in
          vBlub.app/Contents/MacOS.
          Windows and Linux: vblub-app in this folder. Leave all programs in
          one folder, because it starts the others.

          Then choose "New machine" and the image of your installation disc.
          The system installs itself as on a real Mac.

Windows   Unpack the whole ZIP file first. If Windows says that it protected
          your PC, press "More info" and then "Run anyway". Windows with
          Smart App Control switched on refuses it without that button.

          YOUR FILES ARE NOT CLOSED OFF YET: on macOS and Linux, a guest that
          breaks out of its machine reaches only the files of that machine.
          On Windows, it reaches all your files. It cannot start other
          programs, which was tested on Windows 10. So use only systems and
          programs that you trust.

Linux     To install it, start install.py in this folder from a terminal, as
          yourself and without sudo:

              ./install.py

          vBlub is in the menu of your desktop then, and vblub-manager is a
          command. You can delete this folder afterwards. A newer package is
          installed the same way; close vBlub and all machines before. Your
          machines and settings stay as they are. To remove vBlub, but not your
          machines:

              ~/.local/share/vblub-app/current/install.py remove

          vBlub needs glibc 2.35 or newer and the libraries of ALSA and udev
          (libasound.so.2, libudev.so.1). install.py says if one is missing.

          Its window needs a graphics driver with Vulkan, which most desktops
          have, and libraries that belong to most desktops, too. If one is
          missing, vblub-app says so when it starts. On Debian, Ubuntu and
          Mint, this installs them:

              sudo apt install mesa-vulkan-drivers libx11-6 libx11-xcb1 \
                  libxcursor1 libxi6 libxkbcommon0 libxkbcommon-x11-0 \
                  libwayland-client0

          Cards of NVIDIA need the driver of NVIDIA instead of the first one.
          vblub-manager needs none of these.

          vBlub works on Wayland and X11. On Wayland, the window has its icon
          only after install.py.

          The Windows key is Command in the machine. Your desktop keeps some
          combinations for itself, so the machine never gets them. In
          Cinnamon, for example, these are the Windows key alone and together
          with S, O, P, E, D, L, Space and the arrows. In the settings of
          vBlub, under "Keyboard of your Macs", you can choose another key
          for Command, or on X11 let machines get every key.

You need  - an x86-64 computer with macOS 12 or newer (an Intel Mac),
            Windows or Linux
          - a processor with AVX2, BMI2 and FMA (from about 2013 on)
          - an installation disc of your own as an image (.iso, .cdr
            or .dmg)
          - on Linux, and for a Radeon also on Windows: a graphics driver
            with Vulkan. On a Mac, Vulkan is included.
          - for 3D: the ROM of a Mac version of the Radeon 9700, for Mac
            OS X, or of the Radeon 9000 Pro, for Mac OS 9. Without a ROM, a
            machine has a simple graphics card. Few programs with 3D were
            tried with the 9000 Pro so far.

vBlub contains no software by Apple or ATI. Apple's licences allow Mac OS X
only on computers of Apple, and Mac OS 9 only on those that Apple made or
licensed. vBlub gives you no right to use them: check your licence. Use only
discs and ROMs of your own.

The firmware for new machines is
OpenBIOS, a separate program under the GNU General Public License 2; the
folder "OpenBIOS" has its licence and its complete source.

Programs  vblub-app      the window for all machines
          vblub-manager  the same on the command line; --help explains it
          vblub          a single machine; --help explains it
          vblub-usb      only on Linux: the helper for USB devices of this
                         computer, see below

USB       Only on Linux: a machine can get a USB stick or disk of this
sticks    computer as a whole, and also write to it. Switch on "USB devices of
and       this computer" in the settings of the machine, start it, and choose
disks     the stick there. Other devices, such as printers, readers for cards
          and game controllers, stay here so far. A reader with one slot can
          look like a stick; do not give one to a machine.

          Tried so far: one stick with FAT32, with Mac OS X 10.5 on Linux
          Mint with its desktop Cinnamon. Not tried: Mac OS 9, other desktops
          and disks. Have a copy of what matters on the stick. In the machine,
          eject it before you take it back. Many sticks are empty after that
          until you pull them out and put them in again.

          For this, a small helper has to be an administrator for a moment.
          So that no other program can put its own one in its place, it
          belongs to root. An administrator installs it once:

              sudo /bin/sh ~/.local/share/vblub-app/current/usb-helper.sh install

          This makes three files: vblub-usb and usb-helper.sh in
          /usr/lib/vblub, and io.github.blub3.vblub.policy in
          /usr/share/polkit-1/actions. usb-helper.sh is short, and you can
          read it before. All users of the computer can use the helper then,
          but each device needs the password of an administrator, each time.
          A newer vBlub says so if it needs a newer helper; most do not.
          An older vBlub does not put its older helper in the place of a newer
          one. Give devices to machines with the newer vBlub then.

          What stays: at the moment of installing, a bad program that runs as
          you could still exchange these files, and would be an administrator
          then. The checksums only show damage, not who made the files. So
          install it when only programs run that you trust. And any program
          can ask for a password: type it only right after you gave a device
          to a machine, in a window that says "vBlub wants to give a USB
          device of this computer to a machine".

          install.py cannot remove the helper. This does, before or after
          vBlub itself is removed:

              sudo /bin/sh /usr/lib/vblub/usb-helper.sh remove

Connect an AI assistant, such as Claude

          1. Open vBlub and leave it open.
          2. Under Settings, "AI assistants", switch on "AI assistants may
             use vBlub".
          3. In the table below, switch on "May be used" for a machine.
          4. Press "Copy for Claude Code" there, and enter that line in a
             terminal, once. For the Claude app and for others, the page
             has buttons, too.
          5. Check it with: claude mcp list
          6. Start claude and ask: "Which machines are in vBlub?"
             To let it look at a machine, switch on "See the screen" in the
             first row of the table and for the machine, and start it.

          What can go wrong: texts on the screen of a machine, such as a
          web page, can mislead an assistant into doing what you did not
          ask for. So allow only what it needs, and take a snapshot before
          you allow "Mouse and keyboard".

Problems  In the window, "Save report..." under Settings, "About", writes what
          helps to understand a problem, without names or folders. You can
          add it at https://github.com/blub3/vBlub/issues

Licence   LICENSE.txt (Apache License 2.0), NOTICE.txt, THIRD-PARTY.md, the
          files named "LICENSES of ..." and the folder "OpenBIOS".
