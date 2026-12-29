\ Makes the AGP bus with the Radeon known to OpenBIOS, which searches only one
\ PCI bus, and runs the program in the card's ROM. That creates the nodes and
\ properties that Mac OS X looks for, among them ATI's driver.
\
\ Runs before the firmware starts a system. `rom-bytes` and `program`, the
\ offset of the program in the ROM, are defined before this, and the words of
\ nodes.fs.
\
\ Sources: IEEE 1275 and its binding for PCI (names, addresses, tokens), and
\ Darwin's AppleMacRiscPCI for what the system expects of the bus.

\ The bus. Its memory is from 90000000 to 9fffffff, and from f1000000 to f1ffffff as
\ on a real Power Mac G4. The bridge is told the same below.
dev /
new-device
" pci" device-name
" pci" device-type
" AAPL,UniNorth" model
" uni-north" encode-string " compatible" property
f0000000 encode-int 2000000 n, " reg" property
3 " #address-cells" n:
2 " #size-cells" n:
1 " #interrupt-cells" n:
0 encode-int 0 n, " bus-range" property
2000000 encode-int 0 n, f1000000 n, f1000000 n, 0 n, 1000000 n,
1000000 n, 0 n, 0 n, f0000000 n, 0 n, 800000 n,
2000000 n, 0 n, 90000000 n, 90000000 n, 0 n, 10000000 n, " ranges" property
\ A bit for each slot with a name. This is 10, the only one.
10000 encode-int " SLOT-1" s, " slot-names" property
pic " interrupt-parent" n:
fff800 encode-int 0 n, 0 n, 7 n, " interrupt-map-mask" property
8000 encode-int 0 n, 0 n, 1 n, pic n, 30 n, 1 n, " interrupt-map" property

: open true ;
: close ;
: decode-unit
  base @ >r hex $number r> base ! if 0 then b lshift 0 0 rot ;
: encode-unit
  nip nip b rshift 1f and base @ >r hex (u.) r> base ! ;

\ Apple's configuration addresses have a bit for each slot.
: config
  dup fc and 1 2 pick b rshift 1f and lshift or lbflip f0800000 l!
  3 and f0c00000 + ;
: config-l@ config l@ lbflip ;
: config-w@ config w@ wbflip ;
: config-b@ config c@ ;
: config-l! config swap lbflip swap l! ;
: config-w! config swap wbflip swap w! ;
: config-b! config c! ;

\ Everything has its address already, so this only looks it up.
: map-in
  drop nip dup config-l@ swap 3000000 and 1000000 =
  if 3 invert and f0000000 + else f invert and then + ;
: map-out 2drop ;
finish-device
device-end

\ OpenBIOS's words for registers do nothing. PCI devices are little-endian.
: rw@ w@ wbflip ;
: rw! swap wbflip swap w! ;
: rl@ l@ lbflip ;
: rl! swap lbflip swap l! ;
: token 0 swap set-token ;
' c@ 230 token
' c! 231 token
' rw@ 232 token
' rw! 233 token
' rl@ 234 token
' rl! 235 token

: ask $call-parent ;

\ The card in slot 10, and the memory that the bridge passes on. Its register has a
\ bit for each 256 MB in the upper half, and in the lower half one for each 16 MB
\ from f0000000 on. The first of those has the bridge's own registers.
0 0 " 10" " /pci@f0000000" begin-package
2000002 5848 " config-l!" ask
90000000 8010 " config-l!" ask
1000 8014 " config-l!" ask
98000000 8018 " config-l!" ask
99000001 8030 " config-l!" ask
7 8004 " config-w!" ask
8000 " config-w@" ask " vendor-id" n:
8002 " config-w@" ask " device-id" n:
8008 " config-l@" ask dup ff and " revision-id" n:
8 rshift " class-code" n:
802c " config-w@" ask " subsystem-vendor-id" n:
802e " config-w@" ask " subsystem-id" n:
1 " interrupts" n:
42008010 encode-int 0 n, 90000000 n, 0 n, 8000000 n,
1008014 n, 0 n, 1000 n, 0 n, 100 n,
2008018 n, 0 n, 98000000 n, 0 n, 10000 n,
2008030 n, 0 n, 99000000 n, 0 n, rom-bytes n, " assigned-addresses" property
\ As on a real Power Mac G4. Mac OS 9 knows this name, too.
0 0 " AGP_Master" property
\ If the program fails, OpenBIOS says so and goes on. The node then has no name, so
\ nothing below can rely on its path.
99000000 program + 1 byte-load
end-package

\ The first head with a monitor is the screen. Mac OS X's loader (BootX) tells
\ the system only about that one, and OpenBIOS takes the serial port for it.
: has-monitor
  " display-type" 2 pick get-package-property
  if false else drop " NONE" comp 0<> then ;
: use-as-screen
  begin dup while
    has-monitor
    if get-package-path encode-string " screen" property 0 else peer then
  repeat drop ;
dev /aliases
" /pci@f0000000" find-package drop child dup if child then use-as-screen
device-end

\ The bridge as a device on its own bus. Mac OS 9 brings a driver for a node of
\ this name, which switches AGP on. The properties are those in a public listing of
\ an iBook G4's tree.
0 0 " b" " /pci@f0000000" begin-package
" uni-north-agp" device-name
" uni-north-agp" device-type
" uni-north-agp" encode-string " compatible" property
5800 encode-int 0 n, 0 n, 0 n, 0 n, " reg" property
0 0 " assigned-addresses" property
5800 " config-w@" ask " vendor-id" n:
5802 " config-w@" ask " device-id" n:
5808 " config-l@" ask dup ff and " revision-id" n:
8 rshift " class-code" n:
1 " devsel-speed" n:
0 0 " fast-back-to-back" property
0 0 " AGP_Target" property
end-package
