#!/bin/sh
# Installs vBlub's helper for USB devices so that only an administrator can change it, or
# removes it. You start this yourself, once, in a terminal:
#
#     sudo /bin/sh ~/.local/share/vblub-app/current/usb-helper.sh install
#     sudo /bin/sh /usr/lib/vblub/usb-helper.sh remove
#
# It makes these three files and the folder of the first two, and touches nothing else:
#
#     /usr/lib/vblub/vblub-usb          the helper. It is an administrator for a moment, each
#                                       time that you give a USB device to a machine and type
#                                       the password
#     /usr/lib/vblub/usb-helper.sh      this file, for removing without the package
#     /usr/share/polkit-1/actions/io.github.blub3.vblub.policy
#                                       says what the window for the password shows, and that
#                                       it comes each time
#
# What it checks: each file has to have the checksum that files.txt beside it says, so nothing
# is damaged, and nothing is from another package. What that cannot prove: that the package is
# from vBlub. Whoever can exchange these files can exchange files.txt and this file, too. So
# start it when only programs run that you trust. Afterwards, only an administrator can change
# the installed files.
set -u
PATH=/usr/sbin:/usr/bin:/sbin:/bin
LC_ALL=C
export PATH LC_ALL
umask 022

# The number of the helper beside this file. crates/usb/src/installed.rs has the same one.
version=2
folder=/usr/lib/vblub
rules=/usr/share/polkit-1/actions
rule=$rules/io.github.blub3.vblub.policy
# Files that are not at their place yet
new=
# Whether the folder may go away if nothing is in it
is_ours=

stop() {
    echo "usb-helper.sh: $1" >&2
    exit 1
}

# However this ends, no unfinished file stays, and no empty folder.
tidy() {
    # These paths have no spaces.
    [ -z "$new" ] || rm -f -- $new
    [ -z "$is_ours" ] || rmdir "$folder" 2> /dev/null
}

# Stops if somebody else could exchange something in this folder, or in one above it.
check_folder() {
    path=$1
    while :; do
        [ ! -L "$path" ] || stop "$path is a link"
        case $(stat -c '%u %A' "$path") in
        0\ d????-??-?) ;;
        *) stop "$path is no folder that only root can change" ;;
        esac
        [ "$path" != / ] || break
        path=$(dirname "$path")
    done
}

# Reads a file beside this one. It is of somebody else: so no links, at most 16 MB, and at
# most 10 seconds.
take() {
    timeout -s KILL 10 dd if="$source/$1" iflag=nofollow,nonblock,fullblock bs=1M count=16 status=none
}

# prepare NAME TARGET MODE: a file of the package, beside its later place and with its checksum
# compared there, where nobody can change it any more
prepare() {
    next=$(mktemp "$2.new-XXXXXXXX") || stop "cannot write to $(dirname "$2")"
    new="$new $next"
    take "$1" > "$next" || stop "$source/$1 cannot be read"
    is=$(sha256sum < "$next")
    has=
    while read -r sum name; do
        [ "$name" != "$1" ] || has=$sum
    done << END
$list
END
    [ -n "$has" ] || stop "$source/files.txt does not name $1"
    [ "${is%% *}" = "$has" ] || stop "$source/$1 is damaged, or not from this package"
    chown 0:0 "$next" && chmod "$3" "$next" && sync "$next" || stop "cannot write $next"
}

# In one step: at each moment, there is the whole old file or the whole new one.
put() {
    mv -fT -- "$1" "$2" || stop "cannot write $2"
}

# An older helper can have a fault that a newer one has not, and it is for everybody on this
# computer. So nobody gets one back by accident. The installed copy of this file says which
# helper is there; it is replaced first, so it is never older than that.
refuse_older() {
    installed=$(sed -n 's/^version=\([0-9]\{1,9\}\)$/\1/p' "$folder/usb-helper.sh" 2> /dev/null | head -n 1)
    [ "${installed:-0}" -le "$version" ] || stop "the installed helper is newer (number $installed) than \
the one of this package (number $version), and may be without a fault that this one has. Use the newer \
vBlub. Whoever wants the older helper all the same removes the newer one first:
    sudo /bin/sh $folder/usb-helper.sh remove"
}

install() {
    [ -x /usr/bin/pkexec ] || stop "this computer has no pkexec, which asks for the password"
    [ -d "$rules" ] || stop "this computer has no polkit, which asks for the password"
    source=$(dirname "$(readlink -f "$0")")
    [ "$source" != "$folder" ] || stop "this one only removes. Start the usb-helper.sh of a package"
    check_folder "$rules"
    [ -e "$folder" ] || [ -L "$folder" ] || {
        check_folder "$(dirname "$folder")"
        is_ours=yes
        mkdir "$folder" || stop "cannot make $folder"
    }
    check_folder "$folder"
    refuse_older
    list=$(take files.txt) || stop "$source/files.txt cannot be read"
    # Nothing changes before all three are here.
    prepare usb-helper.sh "$folder/usb-helper.sh" 755
    script=$next
    prepare vblub-usb "$folder/vblub-usb" 755
    helper=$next
    prepare io.github.blub3.vblub.policy "$rule" 644
    put "$script" "$folder/usb-helper.sh"
    put "$helper" "$folder/vblub-usb"
    put "$next" "$rule"
    echo "Installed, and only an administrator can change it:"
    echo "    $folder/vblub-usb"
    echo "    $folder/usb-helper.sh"
    echo "    $rule"
    echo "This removes all of it:"
    echo "    sudo /bin/sh $folder/usb-helper.sh remove"
}

# A helper that has a device now goes on, and gives it back when vBlub wants that.
remove() {
    is_ours=yes
    is_there=
    for file in "$rule" "$folder/vblub-usb" "$folder/usb-helper.sh"; do
        # Also what is left if the power failed while this installed something
        for path in "$file" "$file".new-????????; do
            [ -e "$path" ] || [ -L "$path" ] || continue
            is_there=yes
            rm -f -- "$path" || stop "cannot remove $path"
        done
    done
    tidy
    if [ -e "$folder" ]; then
        echo "Left alone, because it has files that are not from vBlub: $folder"
    fi
    if [ -n "$is_there" ]; then
        echo "The helper for USB devices is removed."
    else
        echo "The helper for USB devices is not installed."
    fi
}

main() {
    [ $# = 1 ] || stop "say install or remove"
    [ "$(id -u)" = 0 ] || stop "only an administrator can do this: sudo /bin/sh $0 $1"
    trap tidy EXIT
    trap 'exit 1' HUP INT TERM
    case $1 in
    install | remove) "$1" ;;
    *) stop "say install or remove" ;;
    esac
}

# In one line: a shell reads that whole before it starts anything of it, and nothing after it.
# So nobody can change this file meanwhile.
{ main "$@"; exit; }
