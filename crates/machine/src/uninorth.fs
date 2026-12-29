\ Makes UniNorth's own node the first of the tree. OpenBIOS calls the bridge to
\ its PCI bus "uni-north" as well, as the chip's registers. The driver of Mac OS
\ 9.2.2 for the network card takes the first node with this name for those
\ registers, because it switches the clock of the card on there.
" /uni-n" find-package if
  dup >dn.parent @ >dn.child
  2dup begin 2dup @ <> while @ >dn.peer repeat
  over >dn.peer @ swap ! drop
  2dup @ swap >dn.peer !
  !
then
