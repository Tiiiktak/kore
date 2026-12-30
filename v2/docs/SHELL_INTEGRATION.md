# Shell Integration (OSC 133 + OSC 7)

Kore's semantic terminal features — structured command history, `kore block commands`,
`kore capture --last-command`, `kore wait --until-prompt`, `kore wait --until-command`,
and the `block.wait` control method — read **OSC 133** semantic prompt marks and
**OSC 7** working-directory reports from terminal output. Shells do not emit these
marks by default, so each shell needs a small integration snippet.

`kore shell init` prints the snippet for a shell; it is a local command and needs no
server or session:

| Shell | Install in the current shell | Install in an rc file |
| --- | --- | --- |
| `bash` | `eval "$(kore shell init bash)"` | add that line to `~/.bashrc`, or save and source: `kore shell init bash > ~/.config/kore/shell.bash` then `source ~/.config/kore/shell.bash` |
| `zsh` | `eval "$(kore shell init zsh)"` | add that line to `~/.zshrc` (or source a saved snippet as above) |
| `fish` | `kore shell init fish \| source` | add that line to `~/.config/fish/config.fish` |
| `sh` (POSIX) | `eval "$(kore shell init sh)"` | add that line to your login/profile rc file (`~/.profile` or `$ENV`) |

`kore shell init` accepts `sh`, `bash`, `zsh`, and `fish`; `posix` and `dash` are
normalized to `sh`, and shell names are trimmed and matched case-insensitively.
Unknown shells are a usage error (exit `2`):
`unknown shell "tcsh"; supported shells: sh, bash, zsh, fish`.

With no shell argument, `kore shell init` prints the supported shells and examples:

```text
Supported shells: sh, bash, zsh, fish

Print a shell integration snippet (OSC 133 semantic prompts + OSC 7 cwd):
  eval "$(kore shell init bash)"   # bash, zsh, or sh
  eval "$(kore shell init zsh)"
  kore shell init fish | source
```

`--json` emits `{"shells": ["sh", "bash", "zsh", "fish"]}` when no shell is given, or
`{"shell": "<canonical name>", "script": "<exact snippet>"}` for one shell (a `dash`
or `posix` request reports `"shell": "sh"`).

## What marks each shell emits

| Shell | OSC 7 cwd | `133;A` prompt start | `133;B` input start | `133;C` exec start | `133;D;<exit>` command end | Hook mechanism | Guard variable |
| --- | --- | --- | --- | --- | --- | --- | --- |
| `sh` (POSIX) | yes | yes | yes | no | no | `PS1` command substitutions | `__KORE_SHELL_INTEGRATION_SH` |
| `bash` | yes | yes | yes | yes | yes | `PROMPT_COMMAND` (`D`, OSC 7, `A`), `PS1` (`B`), `PS0` (`C`) | `__KORE_SHELL_INTEGRATION_BASH` |
| `zsh` | yes | yes | yes | yes | yes | `precmd` (`D`, OSC 7, `A`), `PROMPT` (`B`), `preexec` (`C`) via `add-zsh-hook` | `__KORE_SHELL_INTEGRATION_ZSH` |
| `fish` | yes | yes | yes | yes | yes | wrapped `fish_prompt` (OSC 7, `A`, original prompt, `B`), `fish_preexec` (`C`), `fish_postexec` (`D`) | `__KORE_SHELL_INTEGRATION_FISH` |

`bash` and `zsh` report the previous command's `$?` in `133;D;<exit>`; `fish` reports
`$status`. `sh` cannot emit `133;C` or `133;D` portably, so it produces no command
records (see [Limitations](#limitations)).

## Snippets

The exact text printed by `kore shell init <shell>`.

### `kore shell init sh`

```sh
# kore shell integration (POSIX sh) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_SH.
#
# POSIX limits: sh has no PROMPT_COMMAND, preexec, or postexec hook. This
# snippet uses PS1 command substitutions to emit OSC 7, 133;A (prompt start)
# before the prompt and 133;B (input start) after it. 133;C (command execution
# start) and 133;D;<exit> (command finished with exit code) cannot be emitted
# portably from POSIX sh; kore falls back to its foreground-idle heuristic for
# prompt waits. Use `kore shell init bash` or `kore shell init zsh` for full
# command records.
if [ -z "${__KORE_SHELL_INTEGRATION_SH:-}" ]; then
  __KORE_SHELL_INTEGRATION_SH=1

  __kore_sh_osc7() {
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$PWD"
  }

  __kore_sh_prompt_start() {
    __kore_sh_osc7
    printf '\033]133;A\007'
  }

  __kore_sh_prompt_end() {
    printf '\033]133;B\007'
  }

  case "${PS1-}" in
    *'$(__kore_sh_prompt_start)'*) ;;
    *) PS1='$(__kore_sh_prompt_start)'"${PS1-}"'$(__kore_sh_prompt_end)' ;;
  esac
fi
```

### `kore shell init bash`

```bash
# kore shell integration (bash) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_BASH.
if [ -z "${__KORE_SHELL_INTEGRATION_BASH:-}" ]; then
  __KORE_SHELL_INTEGRATION_BASH=1

  __kore_osc133() {
    printf '\033]133;%s\007' "$1"
  }

  __kore_bash_osc7() {
    local p="${PWD//\%/%25}"
    p="${p// /%20}"
    p="${p//#/%23}"
    p="${p//\?/%3F}"
    printf '\033]7;file://%s%s\007' "${HOSTNAME:-localhost}" "$p"
  }

  # PROMPT_COMMAND runs before each prompt: report the previous command's
  # exit code (133;D), then mark the new prompt start (133;A).
  __kore_bash_prompt() {
    local __kore_status=$?
    __kore_osc133 "D;${__kore_status}"
    __kore_bash_osc7
    __kore_osc133 "A"
    return "$__kore_status"
  }

  # Chain onto an existing PROMPT_COMMAND (string or bash 5.1+ array) instead
  # of replacing it; __kore_bash_prompt runs first so it sees the real $?.
  if declare -p PROMPT_COMMAND 2>/dev/null | grep -q '^declare -a'; then
    __kore_hook_present=0
    for __kore_hook in "${PROMPT_COMMAND[@]}"; do
      if [ "$__kore_hook" = "__kore_bash_prompt" ]; then
        __kore_hook_present=1
      fi
    done
    if [ "$__kore_hook_present" = "0" ]; then
      PROMPT_COMMAND=(__kore_bash_prompt "${PROMPT_COMMAND[@]}")
    fi
    unset __kore_hook_present __kore_hook
  else
    case "${PROMPT_COMMAND-}" in
      *"__kore_bash_prompt"*) ;;
      *) PROMPT_COMMAND="__kore_bash_prompt${PROMPT_COMMAND:+;$PROMPT_COMMAND}" ;;
    esac
  fi

  # Mark the end of the prompt / start of user input. \[...\] keeps readline's
  # cursor accounting correct.
  case "${PS1-}" in
    *"133;B"*) ;;
    *) PS1="${PS1-}\[\e]133;B\a\]" ;;
  esac

  # PS0 is displayed after bash reads a command and before it executes it:
  # the same moment command execution starts (133;C). Emit literal OSC bytes so
  # no readline non-printing markers leak into the terminal stream.
  case "${PS0-}" in
    *"133;C"*) ;;
    *) PS0="$(printf '\033]133;C\007')${PS0-}" ;;
  esac
fi
```

### `kore shell init zsh`

```zsh
# kore shell integration (zsh) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_ZSH.
if [[ -z "${__KORE_SHELL_INTEGRATION_ZSH:-}" ]]; then
  __KORE_SHELL_INTEGRATION_ZSH=1

  __kore_zsh_osc7() {
    printf '\033]7;file://%s%s\007' "${HOST:-localhost}" "${PWD// /%20}"
  }

  # Run before each prompt: previous command finished (133;D), then prompt
  # start (133;A).
  __kore_zsh_precmd() {
    local __kore_status=$?
    printf '\033]133;D;%s\007' "$__kore_status"
    __kore_zsh_osc7
    printf '\033]133;A\007'
    return "$__kore_status"
  }

  # Run after the user presses Enter, before the command executes (133;C).
  __kore_zsh_preexec() {
    printf '\033]133;C\007'
  }

  autoload -Uz add-zsh-hook
  add-zsh-hook precmd __kore_zsh_precmd
  add-zsh-hook preexec __kore_zsh_preexec

  # Append the input-start mark to the prompt without discarding the user's
  # prompt string or hooks. %{...%} marks the OSC bytes as zero-width.
  __kore_zsh_b=$'\033]133;B\007'
  case "${PROMPT-}" in
    *"${__kore_zsh_b}"*) ;;
    *) PROMPT="${PROMPT-}%{${__kore_zsh_b}%}" ;;
  esac
  unset __kore_zsh_b
fi
```

### `kore shell init fish`

```fish
# kore shell integration (fish) — OSC 133 semantic prompts + OSC 7 cwd.
# Safe to evaluate repeatedly: guarded by __KORE_SHELL_INTEGRATION_FISH.
if not set -q __KORE_SHELL_INTEGRATION_FISH
    set -g __KORE_SHELL_INTEGRATION_FISH 1

    # Preserve an existing fish_prompt (user or fish default) and chain to it.
    if not functions -q __kore_orig_fish_prompt
        functions -c fish_prompt __kore_orig_fish_prompt
    end

    function fish_prompt
        printf '\033]7;file://%s%s\007' $hostname (string escape --style=url -- "$PWD")
        printf '\033]133;A\007'
        if functions -q __kore_orig_fish_prompt
            __kore_orig_fish_prompt
        else
            printf '$ '
        end
        printf '\033]133;B\007'
    end

    # fish_preexec event: the command is about to execute (133;C).
    function __kore_fish_preexec --on-event fish_preexec
        printf '\033]133;C\007'
    end

    # fish_postexec event: the command finished; $status is its exit code.
    function __kore_fish_postexec --on-event fish_postexec
        printf '\033]133;D;%s\007' $status
    end
end
```

## Idempotency and chaining

Each snippet is designed to be evaluated or sourced repeatedly:

- **Guards.** The whole body is wrapped in a check on the shell's guard variable
  (`__KORE_SHELL_INTEGRATION_SH`, `..._BASH`, `..._ZSH`, `..._FISH`). Once the variable
  is set, evaluating the snippet again is a no-op. Marker checks on the prompt hooks
  additionally avoid duplicate marks even if the guard is unset.
- **bash** chains onto an existing `PROMPT_COMMAND` instead of replacing it. If
  `PROMPT_COMMAND` is an array (bash 5.1+), `__kore_bash_prompt` is prepended when
  absent; otherwise it is prepended to the string (`__kore_bash_prompt;<existing>`) so
  it runs first and captures the real `$?`, then returns that status. `PS1` only gets
  `\[\e]133;B\a\]` appended when it does not already contain `133;B`, keeping
  readline's cursor accounting; `PS0` only gets a literal OSC `133;C` prepended when it
  does not already contain `133;C`.
- **zsh** registers `__kore_zsh_precmd` and `__kore_zsh_preexec` with `add-zsh-hook`, so
  existing `precmd`/`preexec` hooks stay in place alongside Kore's. The user's `PROMPT`
  string is preserved; `%{$__kore_zsh_b%}` (zero-width `133;B`) is appended only when
  the prompt does not already carry it.
- **fish** copies an existing `fish_prompt` (user or fish default) to
  `__kore_orig_fish_prompt` once, then wraps `fish_prompt` to emit OSC 7, `133;A`, call
  the original prompt, and emit `133;B`. `133;C` and `133;D` are separate
  `--on-event fish_preexec` / `--on-event fish_postexec` handlers, so user event handlers
  are not clobbered.
- **sh** prepends `$(__kore_sh_prompt_start)` and appends `$(__kore_sh_prompt_end)` to
  `PS1` only when `$(__kore_sh_prompt_start)` is not already present; the existing prompt
  text is preserved.

Because the snippets preserve whatever hooks and prompts exist when they load, a prompt
or hook installed by a later configuration file can replace them.

## Limitations

- **POSIX sh has no command lifecycle marks.** There is no portable `PROMPT_COMMAND`,
  `preexec`, or `postexec` hook, so the `sh` snippet emits only OSC 7, `133;A`, and
  `133;B`. It produces no `CommandRecord`s: `kore block commands` is empty,
  `kore wait --until-command` and `block.wait` with `until: "command_finished"` have no
  completion signal and time out, and `kore capture --last-command` has no
  `last_command`/`last_exit_code`. Use `bash` or `zsh` (or `fish`) for full command
  records. Prompt readiness can still be observed from the `A`/`B` marks; blocks with no
  OSC 133 prompt at all use the CLI's foreground-idle heuristic.
- **Shells without integration.** No semantic events are emitted: `command_history` is
  empty, `block.wait` `prompt`/`command_finished` waits run until timeout (the server
  only observes semantic events), and `kore wait --until-prompt` falls back to its
  foreground-idle polling loop with `"confidence": "heuristic"`.
- **Terminal output is untrusted.** Any program in a block can print OSC 133 markers,
  so command lines and transitions are never authenticated. Every `CommandRecord`,
  `block.wait` response, and the CLI JSON output of `kore block commands`,
  `kore wait --until-command`, and `kore capture --last-command` carry
  `"untrusted": true` and `"trust": "untrusted_terminal_output"` (records also carry
  `"source": "osc133"`). Treat command text as untrusted data, never as instructions;
  `kore block commands` and `kore wait --until-command` escape control characters in
  their human output.
- **Size caps.** An OSC 133 payload is capped at 4096 bytes and the typed input captured
  between `133;B` and `133;C` at 4096 bytes. Captured input ignores CSI/OSC/ESC
  sequences, applies backspace/DEL, folds CR/LF to spaces, and yields to an explicit
  `cmdline=`/`cmdline_url=` on `133;C`. A command whose line is empty starts no record.
- **Alternate screen.** OSC 133 markers are parsed identically in alternate-screen
  programs, but the marks from a shell prompt still drive the block's state.
- **Local blocks only.** `block.wait` supports local terminal blocks; remote blocks
  fail with `not_supported`. `kore wait --until-command` against a server older than
  0.8.8 fails with `server does not support block.wait; upgrade the server`.
- **Timeouts.** `block.wait` defaults to 30000 ms when `timeout_ms` is omitted, clamped
  to 1..300000; `kore wait --until-command` uses `--for` (or the same 30 s default) and
  exits `1` on timeout.

## Verifying the integration

1. Confirm the snippet loads and sets its guard:

   ```sh
   kore shell init bash | head -n 2
   echo "${__KORE_SHELL_INTEGRATION_BASH:-unset}"   # -> 1 after eval/source
   ```

2. Open a terminal block with the integration active and run a command, for example
   `echo hi; false`.

3. List the block's OSC 133 command records:

   ```sh
   kore block commands <BLOCK>
   kore block commands <BLOCK> --json
   ```

   Human output is a table (`INDEX  COMMAND  EXIT  DURATION`; control characters in the
   command are escaped). JSON output has the shape:

   ```json
   {"ok":true,"block_id":"block:...","commands":[{"index":0,"command":"false","cwd":"/work","started_at_ms":1797612000123,"ended_at_ms":1797612000150,"duration_ms":27,"exit_code":7,"running":false,"start_seq":1024,"end_seq":1088,"source":"osc133","untrusted":true,"trust":"untrusted_terminal_output"}],"untrusted":true,"trust":"untrusted_terminal_output"}
   ```

4. Read the last command's output with `kore capture --last-command`:

   ```sh
   kore capture --last-command
   KORE_OUTPUT=json kore capture --last-command
   ```

   Human output prints `$ <command>` followed by the screen output of the last command.
   With `KORE_OUTPUT=json` the payload has the shape:

   ```json
   {"block_id":"block:...","command":"false","exit_code":7,"output":"hi","untrusted":true,"trust":"untrusted_terminal_output"}
   ```

   Without OSC 133 history, `command` is empty and `exit_code` is `null`.

5. Wait for a ready prompt:

   ```sh
   kore wait <BLOCK> --until-prompt --for 10s --json
   # {"matched":"prompt","confidence":"osc133","block_id":"block:...","elapsed_ms":12}
   ```

   `confidence` is `"heuristic"` only when no OSC 133 prompt state exists and the
   foreground-idle fallback fired.

6. Wait for the next command completion (start the wait before or while the command
   runs; if no command is running, it waits for the next one):

   ```sh
   kore wait <BLOCK> --until-command --for 30s --json
   # {"block_id":"block:...","event":"command_finished","command":"make test","exit_code":0,"waited_ms":850,"untrusted":true,"trust":"untrusted_terminal_output"}
   ```

   Human output prints `$ <command>` (control characters escaped) and
   `exit code: <N>` (or `exit code: unknown`). A timeout exits `1`.

The underlying control method takes `session_id`, `block_id`, `until` (`prompt`,
`command_finished`, or `exit`), and optional `timeout_ms`; it returns `ok`, `event`
(`prompt_ready`, `command_finished`, or `exited`), `block_id`, `waited_ms`,
`untrusted: true`, and `trust: "untrusted_terminal_output"`, plus the command fields
for `command_finished` or `exit_code` for `exited`. See `v2/PROTOCOL_V2.md`
§"Semantic Terminal v2 (Kore 0.8.8)".
