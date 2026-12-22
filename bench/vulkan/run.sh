#!/bin/sh
# Runs the benchmark with the GPU and memory clocks held, then lets them go.
# usage: GPU=848000000 MEM=2028000000 run.sh ./cheetah-vulkan-bench [case prefix...]
gpu=/sys/class/devfreq/28000000.gpu
mem=/sys/class/devfreq/memory-controller
g0=$(cat $gpu/min_freq); g1=$(cat $gpu/max_freq)
m0=$(cat $mem/min_freq); m1=$(cat $mem/max_freq)
restore() {
    echo "$g0" >$gpu/min_freq; echo "$g1" >$gpu/max_freq
    echo "$m0" >$mem/min_freq; echo "$m1" >$mem/max_freq
}
trap restore EXIT INT TERM HUP
hold() {
    echo "$2" >"$1/min_freq"; echo "$2" >"$1/max_freq"; echo "$2" >"$1/min_freq"
}
hold $gpu "${GPU:-848000000}"
hold $mem "${MEM:-2028000000}"
sleep 0.2
echo "# gpu $(cat $gpu/cur_freq) memory $(cat $mem/cur_freq)"
"$@"
status=$?
echo "# gpu $(cat $gpu/cur_freq) memory $(cat $mem/cur_freq) at the end"
exit $status
