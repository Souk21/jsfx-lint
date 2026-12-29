<!--
Builtin functions of JSFX, and their documentation. The linter and the language server are generated from this file.

Each `# ` heading declares a function, and the Markdown under it is its documentation, which is required. Headings
that directly follow each other, without an empty line, share the same documentation.

    # *name(arg, #string, reference*, [optional]) [hidden] "section1", "section2"

- `*` before the name: has side effects
- `[hidden]`: exists, but is never suggested (e.g. because it's obsolete)
- `"section1"`: only available in these sections. Everywhere if there is none.
- `[keyword]` at the end: part of the syntax (`loop` and `while`), so it's only suggested and documented

Written from https://www.reaper.fm/sdk/js/js.php, and from the source code (https://github.com/justinfrankel/jsfx) for
what isn't in the reference.
-->

# abs(x)
Returns the absolute value of `x`.

# acos(x)
Returns the arc cosine of `x`, in radians.

# asin(x)
Returns the arc sine of `x`, in radians.

# atan(x)
Returns the arc tangent of `x`, in radians.

# atan2(x, y)
Returns the arc tangent of `x` divided by `y`, in radians.

# ceil(x)
Rounds up to an integer: `ceil(3.1) == 4`, `ceil(-3.9) == -3`.

# cos(angle)
Returns the cosine of `angle`, which is in radians.

# exp(x)
Returns *e* (about 2.718) raised to the power of `x`. Significantly faster than `pow()` or `^`.

# floor(x)
Rounds down to an integer: `floor(3.9) == 3`, `floor(-3.1) == -4`.

# invsqrt(x)
Returns a fast approximation of the inverse square root, `1 / sqrt(x)`.

# log(x)
Returns the natural logarithm (base *e*) of `x`.

# log10(x)
Returns the base 10 logarithm of `x`.

# max(x, y)
Returns the largest of the two values.

# min(x, y)
Returns the smallest of the two values.

# pow(x, y)
Returns `x` raised to the power of `y`. Same as `x ^ y`.

# rand([x])
Returns a pseudorandom number between 0 and `x`. `x` is rounded down to an integer, and is at least 1.

# sign(x)
Returns the sign of `x`: -1, 0 or 1.

# sin(angle)
Returns the sine of `angle`, which is in radians. Multiply degrees by `$pi / 180` to convert them.

# sqr(x)
Returns the square of `x`. Same as `x * x`, but `x` is only evaluated once.

# sqrt(x)
Returns the square root of `x`.

# tan(angle)
Returns the tangent of `angle`, which is in radians.

# *time([v*])
Returns the number of seconds since January 1, 1970, with a granularity of 1 second. If `v` is specified, it's also set to this value.

*REAPER 4.60+*

# *time_precise([v*])
Returns a system-specific timestamp in seconds, usually with a granularity of much less than 1 millisecond. Useful for benchmarks. If `v` is specified, it's also set to this value.

*REAPER 4.60+*

# *slider_next_chg(sliderindex,nextval*)
Used for sample-accurate automation. Each call returns the sample offset of the next change of the slider in the current block, and sets `nextval` to its value at that offset. Returns 0 or less if there are no more changes.

- If the value is constant during the block, all calls return -1.
- If the entire block is a linear or bezier transition, returns `samplesblock - 1`, and `nextval` is the value at the end of the block.
- If there are inflection points (e.g. a square point), each call returns the offset of the next one, then `samplesblock - 1`, then -1.

Meant for `@block` and `@sample`.

*REAPER 5.0+*

# *slider(sliderindex)
Accesses a slider by index: `slider(1)` is `slider1`. Can be assigned.

```jsfx
val = slider(index);
slider(index) = 1;
```

*REAPER 3.11+*

# *spl(channelindex) "sample"
Accesses the sample of a channel by index: `spl(0)` is `spl0`. Can be assigned. Slightly slower than `splN`.

```jsfx
spl(channel) = value;
spl(5) += spl(3);
```

*REAPER 2.018+*

# *midirecv_buf(offset*, buf, maxlen) "block", "sample"
Receives a MIDI message, SysEx included, into the memory at `buf`. Returns its length, or 0 if there are no more messages.

Messages longer than `maxlen` are passed through automatically. The length of one and two byte messages (e.g. channel pressure) may or may not be 3.

If any `midirecv` function is called, all the events must be received, and the ones to pass through must be sent.

```jsfx
@block
while ((len = midirecv_buf(offset, buf, maxlen)) > 0) (
  midisend_buf(offset, buf, len); // passthrough
);
```

*REAPER 4.60+*

# *midirecv_str(offset*, #string*) "block", "sample"
Receives a MIDI message, SysEx included, into a string. Returns its length, or 0 if there are no more messages (the content of the string is then undefined).

If any `midirecv` function is called, all the events must be received, and the ones to pass through must be sent.

```jsfx
@block
while (midirecv_str(offset, #str)) (
  midisend_str(offset, #str); // passthrough
);
```

*REAPER 4.60+*

# *midirecv(offset*, msg1*, msg2*, [msg3*]) "block", "sample"
Receives a MIDI message. Returns 0 if there are no more messages.

Without `msg3`, `msg2` receives both data bytes: `second + third * 256`.

If any `midirecv` function is called, all the events must be received, and the ones to pass through must be sent. SysEx messages are passed through automatically, use `midirecv_buf()` to receive them.

```jsfx
@block
while (midirecv(offset, msg1, msg2, msg3)) (
  midisend(offset, msg1, msg2, msg3); // passthrough
);
```

*`msg3` requires REAPER 4.60+*

# *midisend_buf(offset, buf, len) "block", "sample"
Sends the MIDI message of `len` bytes that is at `buf` in memory. Returns the length sent, or 0 on error.

It can be a SysEx message. Its leading `$xF0` and trailing `$xF7` are added if necessary, but it's safer to include them.

```jsfx
buf[0] = $x90;
buf[1] = 69;
buf[2] = 127;
midisend_buf(10, buf, 3); // note on, 10 samples into the block
```

*REAPER 4.60+*

# *midisend_str(offset, #str) "block", "sample"
Sends a MIDI message from a string. Returns the length sent, or 0 on error.

It can be a SysEx message. Its leading `$xF0` and trailing `$xF7` are added if necessary, but it's safer to include them.

```jsfx
midisend_str(10, "\x90\x11\x7f"); // note on, 10 samples into the block
```

*REAPER 4.60+*

# *midisend(offset, msg1, msg2, [msg3]) "block", "sample"
Sends a 2 or 3 byte MIDI message, `offset` samples into the current block. Returns 0 on failure, otherwise `msg1`.

Without `msg3`, `msg2` contains both data bytes: `second + third * 256`.

```jsfx
midisend(0, $x90, 69, 127); // note 69 on the first channel, at velocity 127
midisend(10, $xD4, 50); // channel pressure
```

*`msg3` requires REAPER 4.60+*

# *midisyx(offset, msgptr, len) [hidden] "block", "sample"
**Deprecated**, use `midisend_buf()` instead.

Sends a SysEx message from the memory at `msgptr`. Its leading `$xF0` and trailing `$xF7` are added if necessary. It's sent as multiple messages if it crosses a 65,536 item boundary.

# *set_midi_note_name(mode, note, channel, #name)
Sets a name that the MIDI editor shows. An empty name removes it.

- `mode`: 0 for a note, 1 for a CC, 2 for a program, or -1 to clear all the names
- `note`: number of the note, CC or program
- `channel`: -1 for all channels. Ignored for programs.

Not in the official reference. `jsfx_has_set_midi_note_name` is defined in the preprocessor if it's available.

# *convolve_c(dest, src, size)
Multiplies two buffers of `size` complex numbers and stores the result in `dest`. Usually used on the output of `fft()`, to convolve them.

The buffers must not cross a 65,536 item boundary.

# *fft_ipermute(index, size)
Reverts `fft_permute()`, before calling `ifft()`. Use `size / 2` before `ifft_real()`.

# *fft_permute(index, size)
Puts the output of `fft()` in order. Use `size / 2` after `fft_real()`.

# *fft_real(start_index, size)
# *ifft_real(start_index, size)
Performs a FFT (or the inverse with `ifft_real()`) in place, on `size` real numbers. The output is `size / 2` complex numbers, the first one being DC and Nyquist.

- `size` must be a power of 2, up to 32768.
- The buffer must not cross a 65,536 item boundary.
- The output is permuted, use `fft_permute(buffer, size / 2)` to get it in order.
- The result must be scaled down.

# *fft(start_index, size)
# *ifft(start_index, size)
Performs a FFT (or the inverse with `ifft()`) in place, on `size` complex numbers (`size * 2` items: real, imaginary, real...).

- `size` must be a power of 2, from 16 to 32768.
- The buffer must not cross a 65,536 item boundary.
- The output of `fft()` is permuted. To use it in order, call `fft_permute()` before, and `fft_ipermute()` after.
- The result must be scaled down by `1 / size`.

```jsfx
fft(buffer, 512);
fft_permute(buffer, 512);
buffer[32] = 0;
fft_ipermute(buffer, 512);
ifft(buffer, 512);
// The output still has to be scaled by 1 / 512
```

# *mdct(start_index, size)
# *imdct(start_index, size)
Performs a modified DCT (or the inverse with `imdct()`) in place.

- `size` must be 64, 128, 256, 512, 1024, 2048 or 4096.
- `mdct()` takes `size` inputs, and replaces the first half of them with the result. `imdct()` takes `size / 2` inputs, and gives `size` results.
- The buffer must not cross a 65,536 item boundary.
- Windowing is included, so the overlapped results only have to be added.

# __memtop()
Returns the number of memory slots available to the effect.

# *freembuf(top)
Tells the memory manager that the memory from index `top` is no longer used. It's only a hint: the memory may not be freed or cleared.

`top` is the highest index in use plus 1, or 0 if no memory is used.

# *memcpy(dest, source, length)
Copies `length` items of local memory from `source` to `dest`. The result may be undefined if the buffers overlap and one of them crosses a 65,536 item boundary.

# *memset(dest, value, length)
Sets `length` items of local memory to `value`, starting at `dest`.

# *mem_set_values(buf, ...)
Writes the given values to memory, starting at `buf`. Faster than separate writes if there are more than a few values. Limited to 32767 values.

*REAPER 5.28+*

# *mem_get_values(buf, ...*)
Reads memory into the given variables, starting at `buf`. Faster than separate reads if there are more than a few variables. Limited to 32767 variables.

*REAPER 5.28+*

# *mem_multiply_sum(buf1, buf2, length)
Returns the sum of the products of the `length` items of `buf1` and `buf2`.

Some values of `buf1` have a special meaning. Other negative values are undefined.

- -1: sum of the squares of `buf2`
- -2: sum of the absolute values of `buf2`
- -3: sum of `buf2`

*REAPER 6.74+*

# *mem_insert_shuffle(buf, len, value)
Shifts the `len` items of `buf` to the right by one, and sets `buf[0]` to `value`. Returns the item that was removed, the previous `buf[len - 1]`.

*REAPER 6.74+*

# *stack_exch(value*)
Exchanges `value` with the top of the user stack. Returns a reference to `value`, which has its new value.

*REAPER 4.25+*

# *stack_peek(index)
Returns a reference to an item of the user stack. The top has index 0.

*REAPER 4.25+*

# *stack_pop(value*)
Pops the top of the user stack into `value`, and returns a reference to it. Doesn't check if the stack is empty.

*REAPER 4.25+*

# *stack_push(value)
Pushes `value` onto the user stack, which has about 4096 items. Returns a reference to `value`.

*REAPER 4.25+*

# *slider_automate(mask_or_sliderX, [end_touch])
Notifies REAPER that the code changed a slider, to update its display and record the change as automation. Not needed in `@slider`.

The first parameter is a slider variable, or a bitmask: 1 for the first slider, 2 for the second, 4 for the third...

Set `end_touch` to 1 to end the recording of touch automation (*REAPER 6.74+*).

```jsfx
slider_automate(slider4);
slider_automate(2 ^ 3); // same
```

# *slider_show(mask_or_sliderX, value)
Changes the visibility of sliders: 0 hides, 1 shows and -1 toggles. Returns the mask of the ones that are visible, among those that were requested.

`value` is required, so the visibility can't be read without changing it.

The first parameter is a slider variable, or a bitmask: 1 for the first slider, 2 for the second, 4 for the third...

*REAPER 6.30+*

# *sliderchange(mask_or_sliderX)
Notifies REAPER that the code changed a slider, to update its display. Doesn't record automation, use `slider_automate()` for this.

The parameter is a slider variable, or a bitmask: 1 for the first slider, 2 for the second, 4 for the third...

In `@gfx`, `sliderchange(-1)` adds an undo point. This is useful if the user changed the internal state of the effect.

# *atomic_add(dest_val1*, val2)
Atomically adds `val2` to `dest_val1`, and returns the new value of `dest_val1`. Atomic functions are for variables shared between `@gfx` and the other sections, and are rarely needed.

*REAPER 4.5+*

# *atomic_exch(val1*, val2*)
Atomically exchanges `val1` and `val2`, and returns the new value of `val1`. Atomic functions are for variables shared between `@gfx` and the other sections, and are rarely needed.

*REAPER 4.5+*

# *atomic_get(val)
Atomically reads `val`. Atomic functions are for variables shared between `@gfx` and the other sections, and are rarely needed.

*REAPER 4.5+*

# *atomic_set(dest_val1*, val2)
Atomically sets `dest_val1` to `val2`, and returns it. Atomic functions are for variables shared between `@gfx` and the other sections, and are rarely needed.

*REAPER 4.5+*

# *atomic_setifequal(dest*, value, newvalue)
Atomically sets `dest` to `newvalue` if it equals `value`. Returns the old value of `dest`. Atomic functions are for variables shared between `@gfx` and the other sections, and are rarely needed.

*REAPER 4.5+*

# *export_buffer_to_project(buffer,length_samples,nch,srate,track_index,[flags,tempo,planar_pitch]) "gfx"
Writes audio from memory to a file, and inserts it into the project.

- `buffer`: index of the first sample of the first channel
- `length_samples`: number of samples per channel
- `nch`: number of channels
- `srate`: sample rate
- `track_index`: track where it's inserted
- `flags`: bitmask
  - 4: stretch or loop the item to fit the time selection
  - 8, 16, 32: match the tempo of the project at 1x, 0.5x or 2x
  - 64: don't preserve the pitch when matching the tempo
  - 256: loop the item, whatever the user preference is
  - `$x10000`: move the edit cursor to the end of the project
  - `$x20000`: set the tempo of the project to `tempo`, at the insertion point
- `tempo`: ignored without the `$x20000` flag
- `planar_pitch`: 0 (the default) if the channels are interleaved. Otherwise each channel is a separate buffer, and this is the distance between them (*REAPER 6.30+*).

*REAPER 6.05+*

# get_host_numchan()
Returns the number of channels of the track, or of the take.

*REAPER 6.27+*

# *get_host_placement([chain_pos*, flags*, #trackname*])
Returns the index of the track, -1 for the master track, or -2 for a hardware output.

- `chain_pos`: set to the position in the FX chain
- `flags`: set to a bitmask. 1: take FX, 2: record input FX, 4: in an inactive project, 8: in a container (`chain_pos` is then an address, see `TrackFX_GetParamEx` in ReaScript).
- `#trackname`: set to the name of the track. It's empty when called from the audio thread, so use it in `@gfx` or `@serialize`.

*REAPER 6.74+*

# get_pin_mapping(inout, pin, startchan, chanmask)
Returns a bitfield (32 bits at most) of the channels that are mapped to a pin.

- `inout`: 0 for inputs, 1 for outputs
- `pin`: index of the pin
- `startchan`: first channel of the bitfield
- `chanmask`: channels to query, relative to `startchan`

*REAPER 6.27+*

# get_pinmapper_flags()
Returns the pin mapper flags of the effect. If bit 1 is set, unmapped output channels are zeroed, otherwise they are passed through.

*REAPER 6.27+*

# *set_host_numchan(numchan) "gfx"
Sets the number of channels of the track, or of the take.

*REAPER 6.27+*

# *set_pin_mapping(inout, pin, startchan, chanmask, mapping) "gfx"
Sets the channels that are mapped to a pin.

- `inout`: 0 for inputs, 1 for outputs
- `pin`: index of the pin
- `startchan`: first channel of the bitfields
- `chanmask`: channels to change, relative to `startchan`
- `mapping`: bitfield of the channels to map

*REAPER 6.27+*

# *set_pinmapper_flags(flags) "gfx"
Sets the pin mapper flags of the effect. If bit 1 is set, unmapped output channels are zeroed, otherwise they are passed through.

*REAPER 6.27+*

# *match(#needle, #haystack, [...*])
# *matchi(#needle, #haystack, [...*])
Returns 1 if the entire `#haystack` matches the pattern `#needle`, otherwise 0. `matchi()` ignores case.

- `*`: 0 or more characters
- `+`: 1 or more characters
- `?`: 1 character
- `*?` and `+?`: same as `*` and `+`, but lazy

Format specifiers match some types of data, and store it in the additional parameters, or in the global variable named between `{}`:

- `%s`: 1 or more characters (`%0s`: 0 or more, `%5s`: exactly 5, `%5-s`: 5 or more, `%-10s`: 1 to 10, `%3-5s`: 3 to 5)
- `%d`, `%u`, `%x`, `%f`: numbers, with the same length modifiers
- `%c`: one character
- Uppercase (`%S`, `%D`...) is lazy

```jsfx
match("*%4d*", "the value is 8000", value); // value is 8000
match("*%4{value}d*", "the value is 8000"); // same
```

# *sprintf(#str*, format, [...])
Formats a string into `#str`, and returns it.

- `%%`: `%`
- `%s`: string
- `%d`, `%i`: integer
- `%u`: unsigned integer
- `%x`, `%X`: hexadecimal integer
- `%c`: character
- `%f`: floating point
- `%e`, `%E`: scientific notation
- `%g`, `%G`: shortest representation

Most of the modifiers of C are supported, e.g. `%.10s`, `%-10s`, `%+f`, `%.4f`, `%010d`.

Values are either additional parameters, or global variables named between `{}`, e.g. `%{variable}d`.

```jsfx
sprintf(#str, "%.1f dB", gain);
```

# *str_delsub(#str, pos, len)
Deletes `len` bytes of `#str`, starting at `pos`. Returns `#str`.

# str_getchar(#str, offset, [type])
Returns the byte of `#str` at `offset`. A negative offset is relative to the end of the string.

Binary data can be read by specifying a `type`:

- `'c'`, `'cu'`: signed and unsigned char (the default is `'c'`)
- `'s'`, `'su'`: signed and unsigned 16-bit integer
- `'i'`, `'iu'`: signed and unsigned 32-bit integer
- `'f'`: 32-bit float
- `'d'`: 64-bit float

The first letter in uppercase means big endian, e.g. `'S'` or `'Su'`.

# *str_insert(#str, #srcstr, pos)
Inserts `#srcstr` into `#str`, at byte `pos`. Returns `#str`.

# *str_setchar(#str, offset, value, [type])
Sets the byte of `#str` at `offset`. A negative offset is relative to the end of the string. If `offset` is the length of the string, `value` is appended.

Binary data can be written by specifying a `type`, see `str_getchar()`.

# *str_setlen(#str, len)
Changes the length of `#str`, in bytes. Returns `#str`. The length is limited to about 16 KB.

# *strcat(#str, #srcstr)
Appends `#srcstr` to `#str`, and returns `#str`. Same as `#str += #srcstr`.

# strcmp(#str, #str2)
Compares two strings. Case sensitive. Returns -1, 0 (equal) or 1.

# *strcpy_from(#str, #srcstr, offset)
Copies `#srcstr` to `#str`, starting at byte `offset` of `#srcstr`. Returns `#str`.

# *strcpy_fromslider(#str*, slider)
Copies the text of a slider to `#str`, and returns `#str`:

- the file name if it's a file slider
- the label of the current value if the slider has labels
- otherwise, an empty string

`slider` is either an index or a slider variable.

# *strcpy_substr(#str, #srcstr, offset, [maxlen])
Copies `#srcstr` to `#str`, starting at byte `offset` of `#srcstr`, and up to `maxlen` bytes. Returns `#str`.

A negative `offset` is relative to the end of the string. A negative `maxlen` removes bytes from the end.

# *strcpy(#str, #srcstr)
Copies `#srcstr` to `#str`, and returns `#str`. Same as `#str = #srcstr`.

# stricmp(#str, #str2)
Compares two strings, ignoring case. Returns -1, 0 (equal) or 1.

# strlen(#str)
Returns the length of the string, in bytes.

# *strncat(#str, #srcstr, maxlen)
Appends up to `maxlen` bytes of `#srcstr` to `#str`, and returns `#str`.

# strncmp(#str, #str2, maxlen)
Compares up to `maxlen` bytes of two strings. Case sensitive. Returns -1, 0 (equal) or 1.

# *strncpy(#str, #srcstr, maxlen)
Copies up to `maxlen` bytes of `#srcstr` to `#str`, and returns `#str`.

# strnicmp(#str, #str2, maxlen)
Compares up to `maxlen` bytes of two strings, ignoring case. Returns -1, 0 (equal) or 1.

# *gfx_arc(x,y,r, ang1, ang2, [antialias]) "gfx"
Draws an arc of the circle centered at `x`,`y`, between two angles in radians.

*REAPER 4.60+*

# *gfx_blit(source, [scale, rotation, srcx, srcy, srcw, srch, destx, desty, destw, desth, rotxoffs, rotyoffs]) "gfx"
Draws an image, using `gfx_a` and `gfx_mode`. Nothing is drawn if `scale` or `rotation` is missing.

- `source`: 0 to 127 for an image (or a `filename:` line), -1 for the main framebuffer
- `scale`: 1 is the original size
- `rotation`: in radians
- `srcx`, `srcy`, `srcw`, `srch`: source rectangle, the entire image by default
- `destx`, `desty`, `destw`, `desth`: destination rectangle. By default, it's drawn at `gfx_x`,`gfx_y`, and its size is the one of the source multiplied by `scale`.
- `rotxoffs`, `rotyoffs`: center of the rotation, relative to the center of the image

At least 3 parameters are needed to draw something. *More than 3 requires REAPER 4.59+*

# *gfx_blitext(source, coordinatelist, rotation) "gfx"
Same as `gfx_blit()`, but the coordinates are read from memory. `coordinatelist` is the index of 10 values: source x, y, width and height, destination x, y, width and height, and rotation x and y offsets.

*REAPER 2.018+*

# *gfx_blurto(x,y) "gfx"
Blurs the region between `gfx_x`,`gfx_y` and `x`,`y`, then moves `gfx_x`,`gfx_y` to `x`,`y`.

*REAPER 2.018+*

# *gfx_circle(x,y,r,[fill,antialias]) "gfx"
Draws a circle, optionally filled and/or antialiased.

*REAPER 4.60+*

# *gfx_deltablit(srcimg,srcx,srcy,srcw,srch, destx, desty, destw, desth, [dsdx, dtdx, dsdy, dtdy, dsdxdy, dtdxdy, usecliprect]) "gfx"
Draws a rectangle of an image, with control over the texture coordinates `s`,`t`.

- `dsdx`, `dtdx`: change of `s` and `t` for each pixel to the right
- `dsdy`, `dtdy`: change of `s` and `t` for each line
- `dsdxdy`, `dtdxdy`: change of `dsdx` and `dtdx` for each line
- `usecliprect`: 1 by default, set it to 0 to not clip to the source rectangle (*REAPER 5.96+*)

*REAPER 4.59+*

# *gfx_drawchar(c) "gfx"
Draws a character (e.g. `'c'`, or its code) at `gfx_x`,`gfx_y`, then moves `gfx_x` after it.

# *gfx_drawnumber(n, ndigits) "gfx"
Draws a number with `ndigits` digits after the decimal point at `gfx_x`,`gfx_y`, then moves `gfx_x` after it.

# *gfx_drawstr(#str,[flags, right, bottom]) "gfx"
Draws a string at `gfx_x`,`gfx_y`, then moves them so the next string is drawn after it.

`flags`, `right` and `bottom` control the alignment in the rectangle that starts at `gfx_x`,`gfx_y` (*REAPER 5.30+*):

- 1: center horizontally
- 2: align to the right
- 4: center vertically
- 8: align to the bottom
- 256: don't clip the text to the rectangle

*REAPER 4.59+*

# *gfx_getchar([char, unichar*]) "gfx"
Without parameter or with 0, returns the next character of the keyboard queue, or less than 1 if there is none. Otherwise, returns whether the key `char` is currently down.

Calling it at least once makes `mouse_cap` include the modifier keys even when the mouse is not captured.

- Keys are ASCII characters, or `'home'`, `'end'`, `'up'`, `'down'`, `'left'`, `'rght'`, `'f1'` to `'f12'`, `'pgup'`, `'pgdn'`, `'ins'`, `'del'`
- 13 is Enter, and 27 is Escape
- 1 to 26 are Ctrl/Cmd+A to Z, 257 to 282 are Ctrl/Cmd+Alt+A to Z, `'A' + 256` to `'Z' + 256` are Alt+A to Z
- Non-ASCII characters are returned as `('u' << 24) | unicode`, and `unichar` is set to the character (*REAPER 6.74+*)

Some keys are only received if the user enabled "Send all keyboard input to plug-in", which `options:want_all_kb` enables by default.

`gfx_getchar(65536)` returns information about the window: 1 if supported, 2 if focused, 4 if visible (*REAPER 5.96+*).

*REAPER 4.60+*

# *gfx_getdropfile(idx, [#str*])
Gets a file that was dropped on the window. Returns 1 and sets `#str` to its path, or returns 0 if there is no file at this index.

Call it with -1 to clear the list, after reading all the files.

```jsfx
gfx_getdropfile(0, #path) ? (
  // ...
  gfx_getdropfile(-1);
);
```

# *gfx_getfont([#fontface*, ascent*, descent*, internal_leading*]) "gfx"
Returns the index of the current font.

The parameters are set to the name of the font that is actually used, and to its metrics.

*REAPER 4.59+*

# *gfx_getimgdim(image, w*, h*) "gfx"
Gets the width and height of an image. They are set to 0 if it couldn't be loaded.

*REAPER 2.018+*

# *gfx_getpixel(r*, g*, b*) "gfx"
Gets the color of the pixel at `gfx_x`,`gfx_y`, with components between 0 and 1.

# gfx_getsyscol()
Returns the background color of windows on this system, as a packed RGB color.

Not in the official reference.

# *gfx_gradrect(x,y,w,h, r,g,b,a, [drdx, dgdx, dbdx, dadx, drdy, dgdy, dbdy, dady]) "gfx"
Fills a rectangle with a gradient. `r`,`g`,`b`,`a` is the color of the top left corner.

- `drdx`, `dgdx`, `dbdx`, `dadx`: change for each pixel to the right, usually `amount / w`
- `drdy`, `dgdy`, `dbdy`, `dady`: change for each pixel to the bottom, usually `amount / h`

*REAPER 4.59+*

# *gfx_line(x, y, x2, y2, [aa]) "gfx"
Draws a line from `x`,`y` to `x2`,`y2`. It's antialiased unless `aa` is less than 0.5.

*REAPER 4.59+*

# *gfx_lineto(x, y, [aa]) "gfx"
Draws a line from `gfx_x`,`gfx_y` to `x`,`y`, then moves `gfx_x`,`gfx_y` to `x`,`y`. It's antialiased if `aa` is 0.5 or more.

*`aa` is optional since REAPER 4.59*

# *gfx_loadimg(image, #filename) "gfx"
Loads an image file into slot `image` (0 to 127), which is resized to its dimensions. Returns the slot, or -1 on failure.

*REAPER 4.59+*

# *gfx_measurechar(char, w*, h*) "gfx"
Gets the width and height of a character in the current font.

# *gfx_measurestr(#str, w*, h*) "gfx"
Gets the width and height of a string in the current font.

*REAPER 4.59+*

# *gfx_muladdrect(x,y,w,h, mul_r, mul_g, mul_b, [mul_a, add_r, add_g, add_b, add_a]) "gfx"
Multiplies each pixel of a rectangle by `mul_*`, then adds `add_*`. Useful to change the brightness or contrast.

*REAPER 4.59+*

# *gfx_printf(#str, [...]) "gfx"
Formats and draws a string at `gfx_x`,`gfx_y`, then moves them after it. See `sprintf()` for the format.

*REAPER 4.59+*

# *gfx_rect(x, y, w, h, [filled]) "gfx"
Draws a rectangle. It's filled unless `filled` is 0.

*REAPER 4.59+*

# *gfx_rectto(x, y) "gfx"
Fills a rectangle from `gfx_x`,`gfx_y` to `x`,`y`, then moves `gfx_x`,`gfx_y` to `x`,`y`.

# *gfx_roundrect(x,y,w,h,radius,[antialias]) "gfx"
Draws the outline of a rectangle with rounded corners.

*REAPER 4.60+*

# *gfx_set(r,[g,b,a,mode,dest,a2]) "gfx"
Sets `gfx_r`, `gfx_g`, `gfx_b` and other drawing variables.

- With only `r`, it's used for the 3 components
- `a`: `gfx_a`, 1 by default
- `mode`: `gfx_mode`, 0 by default
- `dest`: `gfx_dest`, not changed by default
- `a2`: `gfx_a2`, 1 by default

*REAPER 4.76+*

# *gfx_setcursor(resource_id, [#custom_cursor_name]) "gfx"
Sets the mouse cursor.

- `resource_id`: e.g. 32512 for an arrow. Must not be 0.
- `#custom_cursor_name`: name of a REAPER cursor (e.g. `"arrow"`), used instead of `resource_id` if it's available

*REAPER 4.76+*

# *gfx_setfont(idx, [fontface, sz, flags]) "gfx"
Selects a font, and optionally configures it. This updates `gfx_texth`.

- `idx`: 1 to 16, or 0 for the default bitmap font, which can't be configured
- `fontface`: e.g. `"Arial"`
- `sz`: size, 8 to 100
- `flags`: `'b'` for bold, `'i'` for italics, `'u'` for underline. Several ones can be combined, e.g. `'bi'`.

*REAPER 4.59+*

# *gfx_setimgdim(image, w, h) "gfx"
Resizes an image (0 to 127). The width and height must be 0 to 2048. Its content is then undefined.

*REAPER 4.59+*

# *gfx_setpixel(r, g, b) "gfx"
Sets the color of the pixel at `gfx_x`,`gfx_y`.

# *gfx_showmenu(#str) "gfx"
Shows a popup menu at `gfx_x`,`gfx_y`. Returns the index of the selected item, starting from 1, or 0 if nothing was selected.

Items are separated by `|`. An empty one is a separator. They can start with:

- `#`: grayed out
- `!`: checked
- `>`: opens a submenu
- `<`: last item of the submenu

```jsfx
gfx_showmenu("first||!checked|>submenu|#grayed out|<last of submenu|fourth");
```

*REAPER 4.76+*

# *gfx_transformblit(srcimg, destx, desty, destw, desth, div_w, div_h, table) "gfx"
Draws an image, deformed by a grid of `div_w` by `div_h` points (2 to 64 each).

`table` is the index in memory of `2 * div_w * div_h` values: the `s`,`t` coordinates in the source image of each point, from left to right, then top to bottom. It must not cross a 65,536 item boundary.

*REAPER 4.59+*

# *gfx_triangle(x1,y1,x2,y2,x3,y3,[x4,y4,...]) "gfx"
Fills a triangle, or a convex polygon if there are more than 3 points.

*REAPER 5.0+*

# file_avail(handle)
Returns the number of items that remain in the file, or less than 0 if it's in write mode.

For text files, returns 1, or 0 at the end of the file.

In `@serialize`, `file_avail(0) >= 0` means that the state is being read.

# *file_close(handle) "init", "block", "sample", "gfx", "slider"
Closes a file opened with `file_open()`. Don't use it in `@serialize`.

# *file_mem(handle, offset, length)
Reads (or writes, in `@serialize`) `length` items of local memory, starting at `offset`. Returns the number of items read or written.

In `@serialize`, use 0 as the handle.

# *file_open(index_or_slider) "init", "block", "sample", "gfx", "slider"
Opens a file for reading. Returns a handle, or less than 0 on failure. Don't use it in `@serialize`.

The parameter is one of:

- the index of a `filename:` line
- a file slider
- a string (*REAPER 4.59+*). It's searched in the directory of the effect, then in the `Data` directory. It can be an absolute path (*REAPER 6.17+*).

Close it with `file_close()`.

```jsfx
handle = file_open(slider1);
handle >= 0 ? (
  file_mem(handle, buf, file_avail(handle));
  file_close(handle);
);
```

# *file_rewind(handle)
Goes back to the beginning of the file.

# *file_riff(handle, nch*, samplerate*)
If it's a media file, sets `nch` to the number of channels and `samplerate` to the sample rate. Otherwise, sets them to 0.

To resample the file, set `nch` to `'rqsr'` and `samplerate` to a sample rate before the call. This must be done before reading anything, and changes the value of `file_avail()` (*REAPER 6.29+*).

```jsfx
file_riff(handle, nch, samplerate);
nch ? file_mem(handle, buf, file_avail(handle));
```

# *file_string(handle, #str*)
Reads or writes a string. In `@serialize`, use 0 as the handle, and the string can contain any byte. In a text file, reads a line, which may include the newline.

*REAPER 4.59+*

# *file_text(handle)
Returns 1 if it's a text file (`.txt`), otherwise 0.

Text files contain values separated by newlines or commas: numbers, binary (`b0101`), hexadecimal (`xDEAD`), or simple expressions. `NAME = 1.0` defines a constant. Comments start with `;` or `#`. `file_avail()` must be checked after each read: if it's 0, the last value must be ignored.

# *file_var(handle, variable*)
Reads or writes a variable. In `@serialize`, use 0 as the handle: the same code then saves and restores the state.

```jsfx
@serialize
file_var(0, my_state);
```

# __dbg_getstackptr(arg) [hidden]
Internal function, used to debug the EEL2 compiler.

# __denormal_likely(x) [hidden]
Internal function. Returns `x`, and tells the compiler that it may be a denormal, so it has to be filtered.

# __denormal_unlikely(x) [hidden]
Internal function. Returns `x`, and tells the compiler that it's not a denormal, so filtering it isn't needed.

# printf(format, [...])
Does nothing in JSFX, except in preprocessor blocks (`<? ?>`), where it generates code. Use `gfx_printf()` or `sprintf()` instead.

# get_bypass(index) [hidden]
**Obsolete**: does nothing, and always returns 0.

# set_bypass(index, value) [hidden]
**Obsolete**: does nothing, and always returns 0.

# get_slider(index) [hidden]
**Obsolete**: does nothing, and always returns 0. Use `slider(index)` instead.

# set_slider(index, value) [hidden]
**Obsolete**: does nothing, and always returns 0. Use `slider(index) = value` instead.

# loop(count, code) [keyword]
Evaluates `code` `count` times. `count` is only evaluated once, and nothing is done if it's less than 1.

The number of iterations is limited to about 1,000,000.

```jsfx
loop(32,
  r += b;
  b = r * 1.5;
);
```

# while(condition) (code) [keyword]
Evaluates `code` as long as `condition` is not zero.

```jsfx
while (a < 1000) (
  a += b;
  b *= 1.5;
);
```

With `while(code)`, `code` is repeated until its last statement is zero.

The number of iterations is limited to about 1,000,000.
