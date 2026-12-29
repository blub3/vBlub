\ Starts from the disc this time, or from the disk if the disc starts nothing. The
\ settings memory may name a drive, which an installed Mac OS X writes there. That
\ stays as it is: only the firmware's own copy changes.
\
\ Runs before the firmware starts a system, and only if there is a disc: this
\ OpenBIOS stops for ever at the place that follows one in an empty drive. It also
\ takes a missing file on a disc for one that it found, and then tries no other
\ place. So it gets only one place at a time, the same ones that it tries in a
\ machine without settings, and then what the settings memory says.
\
\ The start area of the disc, %BOOT, comes after that. A disc that only belongs to an
\ installation, like the second one of Mac OS X 10.2, has Apple's loader there but no
\ system, and that loader never comes back.
\
\ \ppc\bootinfo.txt is only looked for if there is a folder \ppc. On an HFS disc without
\ one, this OpenBIOS would never come back from the next HFS volume that it looks at,
\ which can be the disk with the system.

\ Words that are made at a device would belong to it.
: options " /options" find-device ;
: start-places options " boot-device" active-package get-package-property
  if 0 0 then encode-bytes device-end ;
start-places constant places-length constant places
: start-from options encode-string " boot-device" property device-end
  " boot" ['] eval catch if 2drop then ;
: bootinfo " cd:,\ppc" open-dev ?dup
  if close-dev " cd:,\ppc\bootinfo.txt" start-from then ;
: disc-boot " cd:,\\:tbxi" start-from bootinfo
  places places-length 1- 0 max start-from " cd:,%BOOT" start-from ;
options " disc-boot" encode-string " boot-command" property device-end
