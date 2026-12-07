#!/bin/bash
# Shared configuration helpers for the fnOS lifecycle scripts.
#
# The caller must set APP_ROOT, PKG_VAR, PKG_ETC, PKG_HOME, APP_USER and
# APP_GROUP before sourcing this file.

trim_value() {
    local value="${1:-}"
    value="${value#"${value%%[![:space:]]*}"}"
    value="${value%"${value##*[![:space:]]}"}"
    printf '%s' "$value"
}

# Escape a literal value for a sed replacement using the | delimiter.
sed_escape() {
    printf '%s' "${1:-}" | sed 's/[\\&|]/\\&/g'
}

# Relative config paths are resolved against the app's private config
# directory. An absolute path is used as-is.
resolve_config_path() {
    local raw
    raw="$(trim_value "${1:-}")"
    [ -n "${raw}" ] || raw="config.toml"
    case "${raw}" in
        /*) printf '%s\n' "${raw}" ;;
        *) printf '%s\n' "${PKG_ETC}/${raw}" ;;
    esac
}

# Relative music paths are resolved against the app root, except for the
# conventional "home/..." fallback which lives under the app home directory.
resolve_music_path() {
    local raw
    raw="$(trim_value "${1:-}")"
    if [ -n "${raw}" ]; then
        case "${raw}" in
            /*) printf '%s\n' "${raw}" ;;
            shares/*) printf '%s\n' "${APP_ROOT}/${raw}" ;;
            home/*) printf '%s\n' "${PKG_HOME}/${raw#home/}" ;;
            *) printf '%s\n' "${APP_ROOT}/${raw}" ;;
        esac
        return 0
    fi
    local shared="${APP_ROOT}/shares/flux-music"
    if [ -e "${shared}" ]; then
        readlink -f "${shared}" 2>/dev/null || printf '%s\n' "${shared}"
        return 0
    fi
    printf '%s\n' "${PKG_HOME}/music"
}

# Read a quoted string value from the generated TOML file. This deliberately
# supports only the simple values this package writes, so it does not need a
# TOML parser in the FPK.
config_value() {
    local file="$1" key="$2"
    [ -f "${file}" ] || return 0
    sed -n "s/^[[:space:]]*${key}[[:space:]]*=[[:space:]]*\"\\(.*\\)\"/\\1/p" \
        "${file}" 2>/dev/null | head -n 1
}

# Return a human-readable problem when a username cannot be safely embedded in
# the wizard JSON/config; return 1 when it is valid (empty means "keep").
admin_username_problem() {
    local user="${1:-}"
    [ -n "${user}" ] || return 1
    case "${user}" in
        *[!A-Za-z0-9_.-]*)
            printf '管理员账号只能包含字母、数字、下划线、点和短横线。'
            return 0
            ;;
    esac
    if [ "${#user}" -gt 64 ]; then
        printf '管理员账号不能超过 64 个字符。'
        return 0
    fi
    return 1
}

# Return a human-readable problem when the password is invalid; return 1 when
# valid (empty means "keep the existing password").
admin_password_problem() {
    local pass="${1:-}"
    [ -n "${pass}" ] || return 1
    if [ "${#pass}" -lt 8 ]; then
        printf '管理员密码至少需要 8 个字符。'
        return 0
    fi
    if [ "$(printf '%s' "${pass}" | wc -c | tr -d ' ')" -gt 512 ]; then
        printf '管理员密码不能超过 512 字节。'
        return 0
    fi
    if printf '%s' "${pass}" | LC_ALL=C grep -q '[[:cntrl:]]'; then
        printf '管理员密码不能包含换行、制表符等控制字符。'
        return 0
    fi
    return 1
}

# Escape a value for a TOML basic string.
toml_escape() {
    printf '%s' "${1:-}" | sed -e 's/\\/\\\\/g' -e 's/"/\\"/g'
}

# Update only [auth] username/password, preserving comments and every other
# section. An empty username/password means "leave that field unchanged".
set_auth_credentials() {
    local config="$1" user="$2" pass="$3"
    local user_toml pass_toml tmp
    [ -f "${config}" ] || return 1
    user_toml="$(toml_escape "${user}")"
    pass_toml="$(toml_escape "${pass}")"
    if [ -z "${user_toml}" ] && [ -z "${pass_toml}" ]; then
        return 0
    fi

    tmp="${config}.auth.$$"
    if ! AUTH_USER_TOML="${user_toml}" AUTH_PASS_TOML="${pass_toml}" awk '
        BEGIN { in_auth = 0; auth_seen = 0; user_seen = 0; pass_seen = 0 }
        /^[[:space:]]*\[/ {
            section = $0
            gsub(/[[:space:]]/, "", section)
            in_auth = (section == "[auth]")
            if (in_auth) auth_seen = 1
            print
            next
        }
        in_auth && /^[[:space:]]*username[[:space:]]*=/ {
            if (ENVIRON["AUTH_USER_TOML"] != "") {
                print "username = \"" ENVIRON["AUTH_USER_TOML"] "\""
            } else {
                print
            }
            user_seen = 1
            next
        }
        in_auth && /^[[:space:]]*password[[:space:]]*=/ {
            if (ENVIRON["AUTH_PASS_TOML"] != "") {
                print "password = \"" ENVIRON["AUTH_PASS_TOML"] "\""
            } else {
                print
            }
            pass_seen = 1
            next
        }
        { print }
        END {
            if (!auth_seen) {
                exit 4
            } else if (!user_seen && ENVIRON["AUTH_USER_TOML"] != "") {
                exit 2
            } else if (!pass_seen && ENVIRON["AUTH_PASS_TOML"] != "") {
                exit 3
            }
        }
    ' "${config}" > "${tmp}"; then
        rm -f "${tmp}" 2>/dev/null || true
        return 1
    fi
    chmod 600 "${tmp}" 2>/dev/null || true
    if ! mv -f "${tmp}" "${config}" 2>/dev/null; then
        rm -f "${tmp}" 2>/dev/null || true
        return 1
    fi
    chmod 600 "${config}" 2>/dev/null || true
    return 0
}

random_secret() {
    local key
    key="$(openssl rand -hex 32 2>/dev/null || true)"
    if [ -z "${key}" ]; then
        key="$(head -c 32 /dev/urandom 2>/dev/null | od -An -tx1 | tr -d ' \n')"
    fi
    printf '%s' "${key}"
}

write_state() {
    local name="$1" value="$2"
    mkdir -p "${PKG_VAR}" 2>/dev/null || true
    printf '%s\n' "${value}" > "${PKG_VAR}/${name}"
    chmod 600 "${PKG_VAR}/${name}" 2>/dev/null || true
    if id "${APP_USER}" >/dev/null 2>&1; then
        chown "${APP_USER}:${APP_GROUP}" "${PKG_VAR}/${name}" 2>/dev/null || true
    fi
}

# Update only the library path, preserving the rest of the user's config.
set_download_root() {
    local config="$1" music="$2" escaped
    escaped="$(printf '%s' "${music}" | sed 's/[\\&|]/\\&/g')"
    if grep -q '^[[:space:]]*download_root[[:space:]]*=' "${config}" 2>/dev/null; then
        sed -i "s|^[[:space:]]*download_root[[:space:]]*=.*$|download_root = \"${escaped}\"|" "${config}"
    elif grep -q '^\[paths\]' "${config}" 2>/dev/null; then
        sed -i "/^\[paths\]/a download_root = \"${escaped}\"" "${config}"
    else
        printf '\n[paths]\ndownload_root = "%s"\n' "${music}" >> "${config}"
    fi
}

# The wizard JSON is kept with one text field per line so this small sed
# replacement works without requiring Python/TOML on the NAS. Admin credential
# fields are intentionally left blank so saving the page does not reset them.
# An empty music path leaves the field's default untouched, so a first install
# can still hint the conventional share without persisting it.
rewrite_wizard_defaults() {
    local wizard="$1" config="$2" music="$3"
    [ -f "${wizard}" ] || return 0
    local config_escaped music_escaped
    config_escaped="$(printf '%s' "${config}" | sed 's/[\\&|]/\\&/g')"
    if [ -n "${music}" ]; then
        music_escaped="$(printf '%s' "${music}" | sed 's/[\\&|]/\\&/g')"
        sed -i \
            -e "s|\"field\":\"wizard_config_path\"\\(.*\\)\"initValue\":\"[^\"]*\"|\"field\":\"wizard_config_path\"\\1\"initValue\":\"${config_escaped}\"|" \
            -e "s|\"field\":\"wizard_music_path\"\\(.*\\)\"initValue\":\"[^\"]*\"|\"field\":\"wizard_music_path\"\\1\"initValue\":\"${music_escaped}\"|" \
            "${wizard}" 2>/dev/null || true
    else
        sed -i \
            -e "s|\"field\":\"wizard_config_path\"\\(.*\\)\"initValue\":\"[^\"]*\"|\"field\":\"wizard_config_path\"\\1\"initValue\":\"${config_escaped}\"|" \
            "${wizard}" 2>/dev/null || true
    fi
}

path_is_safe() {
    case "$1" in
        ""|*$'\n'*|*$'\r'*|*'"'*) return 1 ;;
        *) return 0 ;;
    esac
}
