\ Makes the sound chip in KeyLargo known to OpenBIOS.
\
\ What the properties mean comes from the programs that read them: Darwin's
\ AppleOnboardAudio (AppleScreamerAudio, AudioDeviceTreeParser) and NetBSD's
\ awacs.c. The numbers of the interrupts, and what Mac OS 9 needs below, are as
\ in the published device tree of a real iMac DV with this chip.

\ The chip, then the channels for output and input; their interrupts in the
\ same order
dev /pci@f2000000/mac-io
new-device
" davbus" device-name
" soundbus" device-type
" davbus" encode-string " screamer" s, " compatible" property
14000 encode-int 1000 n, 8800 n, 100 n, 8900 n, 100 n, " reg" property
18 encode-int 1 n, 9 n, 0 n, a n, 0 n, " interrupts" property
pic " interrupt-parent" n:

\ The part number of the Screamer, by which the driver knows it. Number 5 stands
\ for this Mac's way to connect it.
new-device
" sound" device-name
" soundchip" device-type
" screamer" encode-string " awacs" s, " compatible" property
" 343S0184" model
5 " device-id" n:

\ Without these, Mac OS 9 plays no alert and does not know any input. The rates
\ are 22050 and 44100 Hz, with 16 bits for the fraction.
106b " vendor-id" n:
1 " object-model-version" n:
0 " sub-frame" n:
ffffbf4d " icon-id" n:
ffffbf44 " info-id" n:
ffffbf4d " name-id" n:
2 encode-int 56220000 n, ac440000 n, " sample-rates" property
" none" encode-bytes " default-monitor" property

1 " #-detects" n:
0 " #-features" n:
1 " #-inputs" n:
2 " #-outputs" n:

\ How sockets belong to the chip. If line 2 says that headphones are plugged in,
\ device 2, they get the sound, and otherwise the speaker. The port types are
\ four letters each: hdpn, ispk, sinj.
\
\ An empty text ends the list. Mac OS 9 copies all of it to memory that still
\ holds something else and goes on until it finds one. Without it, the system
\ sometimes took what followed for more and crashed at the start.
" detect index 0 model InSenseBitsDetect bit-mask 2 bit-match 2 device 2"
encode-string
" output index 0 model OutputPort device-mask 2 device-match 2" s,
2dup + 1- bl swap c!
" port-connection 1 port-type 0x6864706e" s,
" output index 1 model OutputPort device-mask 2 device-match 0" s,
2dup + 1- bl swap c!
" port-connection 2 port-type 0x6973706b" s,
" input index 0 model InputPort port-connection 2 port-type 0x73696e6a" s,
" " s,
" sound-objects" property
finish-device
finish-device
device-end
