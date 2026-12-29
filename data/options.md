<!--
Options of the `options:` line of JSFX, and their documentation. The linter and the language server are generated from
this file.

Each `# ` heading declares an option, and the Markdown under it is its documentation, which is required.

    # name
    # name=value

- `value`: describes the value of the option. Options without it are flags.

Written from https://www.reaper.fm/sdk/js/js.php, and from the source code (https://github.com/justinfrankel/jsfx).
-->

# gmem=name
Shares `gmem[]` with the other effects that use the same name. Without it, `gmem[]` is shared with all the effects that don't have this option.

The name can only contain letters, digits, `_` and `.`, unless it is quoted.

# want_all_kb
Enables "Send all keyboard input to plug-in" for new instances of the effect. See `gfx_getchar()`.

# maxmem=slots
Maximum memory available to the effect, in slots. About 8 million by default, and up to 128 million. `__memtop()` returns the memory that is available.

*REAPER 5.10+*

# prealloc=slots
Allocates the first slots of the memory when the effect is loaded. `prealloc=*` allocates all the memory reserved by `maxmem`.

*REAPER 7.02+*

# no_meter
Hides the meters of the effect.

# gfx_idle
Also runs `@gfx` when the window of the effect is closed, maybe less often. `gfx_ext_flags` has the flag 2 when this happens.

*REAPER 6.44+*

# gfx_idle_only
Runs `@gfx` periodically, but never shows it. Meant for effects without a custom interface that need to do some work outside of the audio thread.

*REAPER 6.44+*

# gfx_hz=frequency
Frequency at which `@gfx` should run, e.g. `gfx_hz=60`. It's not reliable, so use `time_precise()` or count samples to measure time.

*REAPER 6.44+*
