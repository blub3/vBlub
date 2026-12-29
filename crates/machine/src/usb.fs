\ Marks the USB controller as the first of the two in KeyLargo. Darwin's
\ AppleUSBOHCI takes it for a card otherwise, and removes keyboard and mouse
\ when the system wants to sleep. The name is the one in the table of the
\ devices' power in Darwin's AppleMacRISC2PE.
dev /pci@f2000000/usb@d
" usb0u048" encode-string " AAPL,clock-id" property
device-end
