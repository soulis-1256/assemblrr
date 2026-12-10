#!/bin/bash
# SPDX-License-Identifier: GPL-3.0-or-later
# assemblrr Docker & WSL2 Docker Desktop helpers

if [ -n "${_ASSEMBLRR_DOCKER_SOURCED:-}" ]; then
    return 0
fi
readonly _ASSEMBLRR_DOCKER_SOURCED=1

_is_wsl_env() {
    grep -qi microsoft /proc/version 2>/dev/null
}

_docker_desktop_exe() {
    echo "${DOCKER_DESKTOP_EXE:-/mnt/c/Program Files/Docker/Docker/Docker Desktop.exe}"
}

_can_launch_docker_desktop() {
    local docker_exe
    docker_exe=$(_docker_desktop_exe)
    [ -f "$docker_exe" ] || return 1
    command -v powershell.exe &>/dev/null || command -v cmd.exe &>/dev/null
}

_launch_docker_desktop() {
    local docker_exe win_exe sq="'" ps_exe
    docker_exe=$(_docker_desktop_exe)
    [ -f "$docker_exe" ] || return 1

    if command -v wslpath &>/dev/null; then
        win_exe=$(wslpath -w "$docker_exe" 2>/dev/null) || win_exe='C:\Program Files\Docker\Docker\Docker Desktop.exe'
    else
        win_exe='C:\Program Files\Docker\Docker\Docker Desktop.exe'
    fi

    if command -v powershell.exe &>/dev/null; then
        ps_exe="${win_exe//"$sq"/"$sq$sq"}"
        powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -Command \
            "Start-Process -FilePath '${ps_exe}'" \
            < /dev/null > /dev/null 2>&1 &
        return 0
    elif command -v cmd.exe &>/dev/null; then
        cmd.exe /c start "DockerDesktop" "$win_exe" \
            < /dev/null > /dev/null 2>&1 &
        return 0
    fi
    return 1
}

_is_wsl_integration_disabled() {
    local out="${1:-}"
    case "$out" in
        *"could not be found in this WSL"*|*"activate the WSL integration"*)
            return 0
            ;;
    esac
    return 1
}

_docker_wsl_integration_hint() {
    local distro="${WSL_DISTRO_NAME:-}"
    if [ -n "$distro" ]; then
        printf '%s\n%s' \
            "Docker Desktop is running on Windows, but WSL2 integration is disabled for distro '${distro}'." \
            "Enable it in Docker Desktop -> Settings -> Resources -> WSL Integration (enable your default distro or toggle '${distro}'), then click Apply & Restart."
    else
        printf '%s\n%s' \
            "Docker Desktop is running on Windows, but WSL2 integration is disabled for this distro." \
            "Enable it in Docker Desktop -> Settings -> Resources -> WSL Integration, then click Apply & Restart."
    fi
}

# Poll until Docker Desktop responds inside WSL2, or fail fast if WSL integration is off.
# Returns: 0 = ready, 1 = timed out / unavailable, 2 = WSL integration disabled (details in DOCKER_VERIFY_ERROR)
_wait_for_wsl_docker_desktop() {
    local wait_msg="$1"
    local check_cli="$2"
    local timeout="${DOCKER_VERIFY_TIMEOUT:-45}"
    local poll_interval="${DOCKER_VERIFY_POLL_INTERVAL:-1}"
    local wsl_disabled_limit="${DOCKER_WSL_DISABLED_RETRIES:-3}"
    local start_sec=$SECONDS elapsed=0 wsl_disabled_hits=0 info_out=""

    _is_wsl_env || return 1
    _can_launch_docker_desktop || return 1

    log_info "Docker daemon is not running. Attempting to start Docker Desktop on Windows..." >&2
    _launch_docker_desktop

    while [ "$elapsed" -lt "$timeout" ]; do
        wait_inline "$wait_msg" "$elapsed"
        sleep "$poll_interval"
        hash -d docker 2>/dev/null || true
        if [ "$check_cli" != "1" ] || command -v docker &>/dev/null; then
            if info_out=$(docker info </dev/null 2>&1); then
                [ -t 2 ] && printf '\r\033[K' >&2
                log_success "Docker Desktop started successfully and is ready." >&2
                return 0
            fi
            if _is_wsl_integration_disabled "$info_out"; then
                wsl_disabled_hits=$((wsl_disabled_hits + 1))
                if [ "$wsl_disabled_hits" -ge "$wsl_disabled_limit" ]; then
                    [ -t 2 ] && printf '\r\033[K' >&2
                    DOCKER_VERIFY_ERROR=$(_docker_wsl_integration_hint)
                    return 2
                fi
            else
                wsl_disabled_hits=0
            fi
        fi
        elapsed=$((SECONDS - start_sec))
    done

    [ -t 2 ] && printf '\r\033[K' >&2
    return 1
}

# Verify Docker CLI + daemon reachability (auto-starting Docker Desktop on WSL2 when available).
# Returns: 0 = ready, 1 = unavailable / daemon not running, 2 = WSL2 integration disabled.
ensure_docker_running() {
    DOCKER_VERIFY_ERROR=""

    if ! command -v docker &>/dev/null; then
        local wrc=0
        _wait_for_wsl_docker_desktop "Waiting for Docker Desktop integration" 1 || wrc=$?
        if [ "$wrc" -eq 0 ] || [ "$wrc" -eq 2 ]; then
            return "$wrc"
        fi
        log_warning "Docker is not installed or not in PATH." >&2
        return 1
    fi

    local info_out=""
    if ! info_out=$(docker info </dev/null 2>&1); then
        if _is_wsl_integration_disabled "$info_out"; then
            DOCKER_VERIFY_ERROR=$(_docker_wsl_integration_hint)
            return 2
        fi
        local wrc=0
        _wait_for_wsl_docker_desktop "Waiting for Docker daemon" 0 || wrc=$?
        return "$wrc"
    fi

    return 0
}

# Backwards-compatible alias
verify_docker() {
    ensure_docker_running "$@"
}

# Wrapper around `docker` that attempts WSL2 Docker Desktop auto-start on failure,
# while preserving the caller's errexit (`set -e`) setting.
run_docker() {
    local had_errexit=0 exit_code=0
    [[ $- == *e* ]] && had_errexit=1

    set +e
    docker "$@"
    exit_code=$?
    [ "$had_errexit" = 1 ] && set -e

    if [ "$exit_code" -ne 0 ]; then
        local info_out="" need_verify=0
        if ! command -v docker &>/dev/null; then
            need_verify=1
        elif ! info_out=$(docker info </dev/null 2>&1); then
            if _is_wsl_integration_disabled "$info_out"; then
                log_error "$(_docker_wsl_integration_hint)"
                return 1
            fi
            need_verify=1
        fi

        if [ "$need_verify" -eq 1 ]; then
            log_warning "Docker daemon is not running or integration is offline. Attempting auto-start..." >&2
            local vrc=0
            ensure_docker_running || vrc=$?
            if [ "$vrc" -eq 0 ]; then
                hash -d docker 2>/dev/null || true
                set +e
                docker "$@"
                exit_code=$?
                [ "$had_errexit" = 1 ] && set -e
                return "$exit_code"
            elif [ "$vrc" -eq 2 ]; then
                log_error "${DOCKER_VERIFY_ERROR:-$(_docker_wsl_integration_hint)}"
                return 1
            else
                log_error "Docker daemon is not running. Please start Docker and try again."
                return 1
            fi
        fi
    fi

    return "$exit_code"
}
