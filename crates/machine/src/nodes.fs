\ Words for the parts of the start script that follow. The lines of each part
\ are joined, and those that begin with a backslash left out.
hex

\ More numbers for a property, and a property with one number
: n, encode-int encode+ ;
: n: >r >r encode-int r> r> property ;
\ One more string for a property
: s, encode-string encode+ ;
: pic " /pci@f2000000" find-package drop " interrupt-parent" rot
  get-package-property drop decode-int nip nip ;
