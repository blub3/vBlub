\ Describes the second processor: the same as the first, but number 1, and not
\ the one that the firmware runs on. By this, systems see that they have to start
\ it.
\
\ Both say which lines of KeyLargo reset them and stop the time. The names and
\ values are as on a real Power Mac G4 (MDD); macio.rs has the same places.

\ Whether two strings are the same
: same? rot over = if comp 0= else 3drop false then ;
\ Whether a property is about the firmware's memory. It changes while it runs.
: of-mmu? 2dup " available" same? >r " translations" same? r> or ;
\ Gives the current node all other properties of another one.
: copy-properties >r 0 0 begin r@ next-property while
  2dup of-mmu? 0= if 2dup r@ get-package-property drop 2over property then
  repeat r> drop ;

\ The same for both, for the first one now
dev /cpus
2 " #cpus" n:
active-package child get-package-path find-device
71 " soft-reset" n:
73 " timebase-enable" n:
" /pci@f2000000/mac-io/gpio" find-package drop " gpio-parent" n:
1 " gpio-mask" n:
1 " gpio-value" n:

active-package
dev /cpus
new-device
copy-properties
1 " reg" n:
72 " soft-reset" n:
74 " cpu-interrupt-enable" n:
" stopped" encode-string " state" property
finish-device
device-end

\ Lets a processor of Mac OS X sleep while it has nothing to do. With two, its
\ driver MacRISC2CPU does not allow that, and the idle one would run round a
\ loop at full speed. `fn=1` is the kernel's own option for it. Real processors
\ have caches, which may be the reason of the driver; these have none.
\
\ Only the device tree changes, from which Mac OS X's loader takes the options.
\ So the settings memory keeps what the user wrote, also for a machine that has
\ one processor again. An `fn=` of the user counts.

\ The options as they are, without the zero at the end
: start-options " boot-args" active-package get-package-property if 0 0 then
  dup if 2dup 1- + c@ 0= if 1- then then ;
\ Whether a string has a word that starts with `fn=`
: has-fn? false -rot 2 - 0 max 0 ?do
  dup i + 3 " fn=" same? if
    i if dup i + 1- c@ bl <= else true then if nip true swap then
  then loop drop ;
\ The loader has room for 239 characters.
: allow-naps start-options 2dup has-fn? over d# 234 > or if 2drop else
  encode-bytes "  fn=1" encode-string encode+ " boot-args" property then ;

dev /options
allow-naps
device-end
