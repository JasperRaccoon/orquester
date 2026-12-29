#!/usr/bin/env bash
# Shared by the ensure-*.sh scripts beside it. Sourced, not executed.

# Adds <name>=<value> under a comment, unless the env file has a <name>= line; the file ends up 0600.
ensure_env_line() { # ensure_env_line <log-tag> <env-file> <name> <value> <comment>
  local tag="$1" env_file="$2" name="$3" value="$4" comment="$5"
  if [ ! -f "$env_file" ]; then
    echo "[$tag] $env_file does not exist — nothing to update" >&2
    return 1
  fi
  if grep -q "^$name=" "$env_file"; then
    echo "[$tag] $name already set in $env_file — left as is"
    return 0
  fi
  # Appending keeps the file's owner and mode; a missing final newline would glue the lines.
  if [ -s "$env_file" ] && [ -n "$(tail -c 1 "$env_file")" ]; then
    printf '\n' >> "$env_file"
  fi
  printf '# %s\n%s=%s\n' "$comment" "$name" "$value" >> "$env_file"
  chmod 600 "$env_file"
  echo "[$tag] added $name=$value to $env_file"
}
