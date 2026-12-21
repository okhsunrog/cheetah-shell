# shellcheck shell=bash
# Sourced by check-pointer. The driver supplies the private runtime,
# pointer, frame sampler and process cleanup trap.

cleanup_test_browser() {
    local pid
    if [[ ${model_id:-} == chromium-browser && -s $runtime/launch-pids ]]; then
        while read -r pid; do
            if [[ $pid =~ ^[1-9][0-9]+$ && -r /proc/$pid/cmdline ]] &&
                grep -azFq -- "--user-data-dir=$runtime/apps/cheetah-shell/profiles/" "/proc/$pid/cmdline"; then
                kill "$pid" 2>/dev/null || true
                for _ in {1..80}; do kill -0 "$pid" 2>/dev/null || break; sleep .05; done
            fi
        done < "$runtime/launch-pids"
    fi
}

prepare_test_application() {
    # The service, its fallback and the delegating wrapper use the same
    # desktop ID. The test client deliberately reports a different app_id.
    case ${1:-} in
    dbus|fallback|delegated|scope|new-window|browser|editor|history|slow)
        export CHEETAH_RESTORE_TASKS=1 CHEETAH_PRIVATE_TEST_BUS=1
        model_id=org.cheetah.Probe
        mkdir -p "$XDG_CONFIG_HOME/cheetah-shell"
        echo org.cheetah.Probe > "$XDG_CONFIG_HOME/cheetah-shell/home-apps"
        history="$XDG_STATE_HOME/cheetah-shell/tasks-v1.json"
        if [[ $1 == slow ]]; then
            touch "$runtime/wait-for-window"
        elif [[ $1 == history ]]; then
            echo org.cheetah.Other >> "$XDG_CONFIG_HOME/cheetah-shell/home-apps"
            echo StartupWMClass=org.cheetah.FrameProbe >> "$runtime/apps/applications/$model_id.desktop"
            cat > "$runtime/apps/applications/org.cheetah.Other.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=Another Probe
StartupWMClass=org.cheetah.FrameProbe
Exec="$runtime/bin/launch-probe" --purple
ENTRY
        elif [[ $1 == dbus || $1 == fallback ]]; then
            export CHEETAH_DBUS_ACTIVATION=1
            sed -i 's/ %U$/ --pair %U/' "$runtime/apps/applications/org.cheetah.Probe.desktop"
            echo DBusActivatable=true >> "$runtime/apps/applications/org.cheetah.Probe.desktop"
        elif [[ $1 == editor ]]; then
            export CHEETAH_DBUS_ACTIVATION=1
            : "${CHEETAH_TEST_EDITOR:?set CHEETAH_TEST_EDITOR to an absolute gnome-text-editor path}"
            [[ $CHEETAH_TEST_EDITOR == /* && -x $CHEETAH_TEST_EDITOR ]]
            model_id=org.gnome.TextEditor
            echo "$model_id" >"$XDG_CONFIG_HOME/cheetah-shell/home-apps"
            echo ru >"$XDG_CONFIG_HOME/cheetah-shell/language"
            # A D-Bus-only entry exercises a real GTK4 client and the
            # desktop action without an alternative Exec command.
            cat > "$runtime/apps/applications/$model_id.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=Text Editor
Name[ru]=Текстовый редактор
DBusActivatable=true
Actions=new-window;

[Desktop Action new-window]
Name=New Window
ENTRY
        elif [[ $1 == browser ]]; then
            # A real Chrome/Chromium instance on its own nested profile.
            # Never attach to the desktop browser or load a remote page.
            export CHEETAH_TEST_BROWSER=${CHEETAH_TEST_BROWSER:?set CHEETAH_TEST_BROWSER to the full browser path}
            [[ $CHEETAH_TEST_BROWSER == /* && -x $CHEETAH_TEST_BROWSER ]]
            model_id=chromium-browser
            echo "$model_id" >"$XDG_CONFIG_HOME/cheetah-shell/home-apps"
            mkdir -p "$runtime/home"
            printf '%s\n' '<body style="background:#254956"></body>' > "$runtime/first.html"
            printf '%s\n' '<body style="background:#45794e"></body>' > "$runtime/second.html"
            cat > "$runtime/apps/applications/$model_id.desktop" <<ENTRY
[Desktop Entry]
Type=Application
Name=Browser
Exec="$runtime/bin/chromium" --app=file://$runtime/first.html
Actions=new-window;

[Desktop Action new-window]
Name=New Window
Exec="$runtime/bin/chromium" --app=file://$runtime/second.html
ENTRY
            cat > "$runtime/bin/chromium" <<BROWSER
#!/usr/bin/env bash
set -euo pipefail
export HOME="$runtime/home" XDG_CACHE_HOME="$runtime/cache"
unset CHROME_USER_DATA_DIR CHROME_CONFIG_HOME
[[ \$1 == --ozone-platform=wayland && \$2 == "--user-data-dir=$runtime/apps/cheetah-shell/profiles/\$WAYLAND_DISPLAY/$model_id" ]]
echo "\$\$" >> "$runtime/launch-pids"
exec "\$CHEETAH_TEST_BROWSER" --no-first-run --no-default-browser-check --disable-background-networking --disable-component-update --disable-sync --disable-extensions --password-store=basic --host-resolver-rules="MAP * ~NOTFOUND" "\$@"
BROWSER
            chmod +x "$runtime/bin/chromium"
        elif [[ $1 == new-window ]]; then
            cat >> "$runtime/apps/applications/org.cheetah.Probe.desktop" <<ENTRY
Actions=new-window;new-private-window;

[Desktop Action new-window]
Name=New Window
Exec="$runtime/bin/launch-probe" --purple %U

[Desktop Action new-private-window]
Name=Private
Exec=false
ENTRY
        elif [[ $1 == scope ]]; then
            # Opt in to the real user manager for this single, bounded scope.
            # Only systemd-run accesses it. Keep clients on our private bus.
            : "${CHEETAH_TEST_SYSTEMD_RUN:?set CHEETAH_TEST_SYSTEMD_RUN to an absolute systemd-run binary}"
            [[ $CHEETAH_TEST_SYSTEMD_RUN == /* && -x $CHEETAH_TEST_SYSTEMD_RUN ]]
            export CHEETAH_SYSTEMD_RUN="$runtime/bin/scope"
            cat > "$CHEETAH_SYSTEMD_RUN" <<'SCOPE'
#!/usr/bin/env bash
set -eu
if [[ $1 == --version ]]; then exec "$CHEETAH_TEST_SYSTEMD_RUN" --version; fi
manager="/run/user/$(id -u)"
exec env XDG_RUNTIME_DIR="$manager" DBUS_SESSION_BUS_ADDRESS="unix:path=$manager/bus" \
  "$CHEETAH_TEST_SYSTEMD_RUN" --property=RuntimeMaxSec=60s \
  --setenv="XDG_RUNTIME_DIR=$XDG_RUNTIME_DIR" --setenv="DBUS_SESSION_BUS_ADDRESS=$DBUS_SESSION_BUS_ADDRESS" "$@"
SCOPE
            chmod +x "$CHEETAH_SYSTEMD_RUN"
            cat > "$runtime/bin/launch-probe" <<PROBE
#!/usr/bin/env bash
echo "\$\$" >> "$runtime/launch-pids"
unset XDG_ACTIVATION_TOKEN
(sleep .55; exec "$target/debug/examples/frame-client" --pair) &
exit 0
PROBE
        else
            cat > "$runtime/bin/launch-probe" <<PROBE
#!/usr/bin/env bash
echo "\$\$" >> "$runtime/launch-pids"
# The launcher itself exits before the GUI process connects.
(sleep .35; exec "$target/debug/examples/frame-client" --pair --activate-last) &
exit 0
PROBE
        fi
        if [[ $1 == dbus || $1 == editor ]]; then
            mkdir -p "$runtime/apps/dbus-1/services"
            cat > "$runtime/apps/dbus-1/services/$model_id.service" <<ENTRY
[D-BUS Service]
Name=$model_id
Exec=$runtime/bin/dbus-probe
ENTRY
            cat > "$runtime/bin/dbus-probe" <<PROBE
#!/usr/bin/env bash
set -eu
export WAYLAND_DISPLAY=cheetah-shell-0 GTK_A11Y=none GTK_USE_PORTAL=0 GDK_BACKEND=wayland
test -S "$runtime/cheetah-shell-0"
echo "\$\$" >> "$runtime/bus-pids"
exec >"$artifacts/probe.log" 2>&1
if [[ $1 == editor ]]; then
    exec "\$CHEETAH_TEST_EDITOR" --gapplication-service
else
    exec "$target/debug/examples/frame-client" --pair --dbus
fi
PROBE
            chmod +x "$runtime/bin/dbus-probe"
        fi
        ;;
    esac
}

# Both entries open the same executable, report the same app_id and use
# the same StartupWMClass. Follow the actual presentation order across a
# restart. No activation at startup or relaunch on icon reuse is allowed.
check_visit_order() {
    history_is() {
        local expected=$1
        for _ in {1..100}; do
            if jq -e --argjson ids "$expected" '.desktop_ids==$ids' "$history" >/dev/null 2>&1; then return 0; fi
            sleep .04
        done
        cat "$history" >&2
        return 1
    }
    go_home_from_app() {
        printf '%s\n' '200 787' press '200 514' >&3
        await_frame "$1-overview" pill 189,115
        echo release >&3
        sleep .4
        printf '%s\n' '200 787' press '200 514' release >&3
        await_frame "$1-home" workspace 18,696
        sleep .45
    }
    await_frame first blue 14,320
    history_is '["org.cheetah.Probe"]'
    go_home_from_app first
    printf '%s\n' '125 198' press release >&3
    await_frame second purple 14,320
    history_is '["org.cheetah.Other","org.cheetah.Probe"]'
    go_home_from_app second
    printf '%s\n' '49 198' press release >&3
    await_frame reused blue 14,320
    history_is '["org.cheetah.Probe","org.cheetah.Other"]'
    [[ $(wc -l < "$runtime/launch-pids") == 2 ]]
    swaymsg '[title="^Cheetah"] kill' >/dev/null
    wait "$shell_pid"
    shell_pid=
    "$target/debug/cheetah-shell" >"$artifacts/restart.log" 2>&1 &
    shell_pid=$!
    await_frame fresh workspace 18,696
    printf '%s\n' '200 787' press '200 510' release >&3
    await_frame previous pill 189,115
    sleep .45
    [[ $(wc -l < "$runtime/launch-pids") == 2 ]]
    printf '%s\n' '200 355' press release >&3
    await_frame restored blue 14,320
    history_is '["org.cheetah.Probe","org.cheetah.Other"]'
    [[ $(wc -l < "$runtime/launch-pids") == 3 ]]
    echo 'Separate applications with identical hints, visit order and manual restore verified.'
}

check_test_application() {
    local count
    editor_window() {
        for ((i=0; i<180; i++)); do
            if [[ $(grep -c 'launcher window mapped' "$artifacts/shell.log") == "$1" ]]; then break; fi
            sleep .06
        done
        [[ $(grep -c 'launcher window mapped' "$artifacts/shell.log") == "$1" ]]
        sleep .45
        timeout 5s grim -o HEADLESS-1 "$artifacts/editor-$1.png"
    }
    await_frame home workspace 18,696
    sleep .3
    printf '%s\n' '49 198' press release >&3
    if [[ $1 == browser ]]; then
        # A cold browser under load can outlive the eight-second tile.
        # A late first mapping must stay on Home until a fresh tap. The
        # process count below must be the same on both paths.
        local start=$SECONDS
        for _ in {1..300}; do
            if [[ -s $history ]] &&
                jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history" >/dev/null; then
                if ((SECONDS-start >= 9)) && ! grep -q 'launcher window mapped' "$artifacts/shell.log"; then
                    await_frame late-browser workspace 18,696
                    printf '%s\n' '49 198' press release >&3
                fi
                break
            fi
            sleep .1
        done
        jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history"
    fi
    if [[ $1 == slow ]]; then
        for _ in {1..100}; do
            [[ -s $runtime/launch-pids ]] && break
            sleep .05
        done
        [[ -s $runtime/launch-pids ]]
        # The animation expires before a slow process maps its first root.
        sleep 8.4
        await_frame timed-out workspace 18,696
        printf '%s\n' '49 198' press release >&3
        sleep .65
        [[ $(wc -l < "$runtime/launch-pids") == 1 ]]
        printf '%s\n' '200 350' press release >&3
        await_frame dismissed workspace 18,696
        rm "$runtime/wait-for-window"
        for _ in {1..180}; do
            if jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history" >/dev/null 2>&1; then break; fi
            sleep .06
        done
        jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history"
        await_frame late workspace 18,696
        printf '%s\n' '49 198' press release >&3
        await_frame reused blue 14,320
        [[ $(wc -l < "$runtime/launch-pids") == 1 ]]
        echo 'A slow start outlived its tile without duplicating its process or stealing focus.'
        return
    elif [[ $1 == history ]]; then
        check_visit_order
        return
    elif [[ $1 == delegated ]]; then
        # The token, sent before the first buffer, explicitly chose window 2.
        await_frame delegated purple 14,320
    else
        if [[ $1 == editor ]]; then editor_window 1; else await_frame first blue 14,320; fi
        sleep .3
        if [[ $1 == new-window || $1 == browser || $1 == editor ]]; then
            printf '%s\n' '200 787' press '200 514' >&3
            await_frame first-raised pill 189,115
            echo release >&3
            sleep .4
            printf '%s\n' '160 116' press release >&3
            await_frame window-menu pill 227,150
            sleep .2
            printf '%s\n' '160 154' press release >&3
        else
            # Switch to the second window in the pair.
            printf '%s\n' '329 784' press '70 784' release >&3
        fi
        if [[ $1 == editor ]]; then editor_window 2; else await_frame second purple 14,320; fi
    fi
    sleep .3
    jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history"
    printf '%s\n' '200 787' press '200 514' >&3
    await_frame raised pill 189,115
    echo release >&3
    sleep .35
    if [[ $1 == editor ]]; then
        [[ $(wc -l < "$runtime/bus-pids") == 1 ]]
        [[ $(grep -c 'application activated over D-Bus' "$artifacts/shell.log") == 2 ]]
        [[ $(grep -oE 'TaskId\([0-9]+\)' "$artifacts/shell.log" | sort -u | wc -l) == 2 ]]
        timeout 4s grim -o HEADLESS-1 "$artifacts/two-windows.png"
        printf '%s\n' '200 385' press '200 85' release >&3
        sleep .8
        await_frame still-open pill 189,115
        jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history"
        printf '%s\n' '200 385' press '200 85' release >&3
        await_frame empty workspace 18,696
        jq -e '.desktop_ids==[]' "$history"
        echo 'GNOME Text Editor, two windows in one D-Bus service, close and history verified.'
        return
    fi
    printf '%s\n' '200 787' press '200 514' release >&3
    await_frame returned workspace 18,696
    sleep .45
    printf '%s\n' '49 198' press release >&3
    await_frame recent purple 14,320
    sleep .35
    printf '%s\n' '200 787' press '200 514' >&3
    await_frame both pill 189,115
    echo release >&3
    sleep .4
    printf '%s\n' '200 385' press '200 85' release >&3
    await_frame survivor blue 216,525
    jq -e --arg id "$model_id" '.desktop_ids==[$id]' "$history"
    printf '%s\n' '200 787' press '200 514' release >&3
    await_frame returned-again workspace 18,696
    sleep .45
    printf '%s\n' '49 198' press release >&3
    await_frame remaining blue 14,320
    if [[ $1 == dbus ]]; then
        [[ ! -e $runtime/launch-pids && $(wc -l < "$runtime/bus-pids") == 1 ]]
        [[ $(grep -c 'received activation' "$artifacts/probe.log") == 1 ]]
        grep -q '^output refresh [1-9][0-9]*$' "$artifacts/probe.log"
        grep -q 'application activated over D-Bus' "$artifacts/shell.log"
    else
        count=1
        if [[ $1 == scope ]]; then
            sed -E 's/\x1B\[[0-9;]*[mK]//g' "$artifacts/shell.log" | grep -q 'scoped=true'
        fi
        if [[ $1 == new-window || $1 == browser ]]; then count=2; fi
        [[ $(wc -l < "$runtime/launch-pids") == "$count" && ! -e $runtime/bus-pids ]]
    fi
    printf '%s\n' '200 787' press '200 514' >&3
    await_frame last pill 189,115
    echo release >&3
    sleep .4
    printf '%s\n' '200 385' press '200 85' release >&3
    await_frame empty workspace 18,696
    jq -e '.desktop_ids==[]' "$history"
    echo "$1 activation, multi-window reuse, last presentation and history verified."
}
