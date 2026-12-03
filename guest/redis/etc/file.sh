# file.sh write TEXT | read
#
# write: puts TEXT into a file on the node's disk and asks the kernel to make it durable.
# read:  shows what is in that file.
# The lines that start with DETVM-FILE are what the checks look for.

file=/data/detvm-file
case "$1" in
    read)
        if [ -f "$file" ]; then
            echo "DETVM-FILE: the disk holds: $(cat "$file")"
        else
            echo "DETVM-FILE: the disk holds no such file"
            exit 1
        fi
        ;;
    *)
        echo "DETVM-FILE-CONTENT $2" > "$file" && sync && echo "DETVM-FILE: written and synced: $(cat "$file")"
        ;;
esac
