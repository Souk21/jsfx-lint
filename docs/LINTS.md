# Lints

- [Lints](#lints)
  - [arg\_must\_be\_namespace](#arg_must_be_namespace)
  - [arg\_never\_read](#arg_never_read)
  - [discarded\_param](#discarded_param)
  - [duplicate\_argument](#duplicate_argument)
  - [duplicate\_modifier](#duplicate_modifier)
  - [empty\_modifier](#empty_modifier)
  - [fully\_shadowed\_argument](#fully_shadowed_argument)
  - [gfx\_blit\_draws\_nothing](#gfx_blit_draws_nothing)
  - [global\_never\_read](#global_never_read)
  - [global\_never\_written](#global_never_written)
  - [implicit\_parens](#implicit_parens)
  - [implicitly\_passing\_zero](#implicitly_passing_zero)
  - [import\_not\_found](#import_not_found)
  - [import\_unreadable](#import_unreadable)
  - [import\_without\_section](#import_without_section)
  - [inaccessible\_global](#inaccessible_global)
  - [incompatible\_contexts](#incompatible_contexts)
  - [inconsistent\_casing](#inconsistent_casing)
  - [invalid\_lhs\_assignment](#invalid_lhs_assignment)
  - [looks\_like\_slider\_n](#looks_like_slider_n)
  - [loop\_as\_condition](#loop_as_condition)
  - [loop\_as\_r\_value](#loop_as_r_value)
  - [malformed\_filename](#malformed_filename)
  - [mixed\_and\_or](#mixed_and_or)
  - [object\_access\_unused](#object_access_unused)
  - [overwriting\_arg](#overwriting_arg)
  - [overwritten\_memory\_write](#overwritten_memory_write)
  - [param\_count](#param_count)
  - [parse\_error](#parse_error)
  - [partially\_shadowed\_argument](#partially_shadowed_argument)
  - [preprocessor\_error](#preprocessor_error)
  - [read\_unreadable](#read_unreadable)
  - [ref\_arg\_in\_incompatible\_modifier](#ref_arg_in_incompatible_modifier)
  - [sample\_section\_without\_audio\_io](#sample_section_without_audio_io)
  - [shadowed\_slider\_n](#shadowed_slider_n)
  - [shift\_out\_of\_range](#shift_out_of_range)
  - [slider\_invalid\_identifier](#slider_invalid_identifier)
  - [slider\_labels](#slider_labels)
  - [slider\_out\_of\_range](#slider_out_of_range)
  - [slider\_over\_max\_id](#slider_over_max_id)
  - [slider\_parser](#slider_parser)
  - [slider\_without\_description](#slider_without_description)
  - [sprintf\_params](#sprintf_params)
  - [string\_arg\_in\_local\_mod](#string_arg_in_local_mod)
  - [string\_handle\_comparison](#string_handle_comparison)
  - [too\_many\_params](#too_many_params)
  - [unchanged\_slider\_notified](#unchanged_slider_notified)
  - [unknown\_function](#unknown_function)
  - [unknown\_option](#unknown_option)
  - [unknown\_section](#unknown_section)
  - [unknown\_slider](#unknown_slider)
  - [unnecessary\_comma](#unnecessary_comma)
  - [unnecessary\_semicolon](#unnecessary_semicolon)
  - [unreachable\_code](#unreachable_code)
  - [unreachable\_function](#unreachable_function)
  - [unused\_function](#unused_function)
  - [unused\_modifier\_arg](#unused_modifier_arg)
  - [unused\_slider](#unused_slider)
  - [useless\_expression](#useless_expression)
  - [useless\_object](#useless_object)
  - [useless\_ref\_arg](#useless_ref_arg)
  - [write\_to\_non\_writable](#write_to_non_writable)
  - [wrong\_context](#wrong_context)
  - [wrong\_section\_param](#wrong_section_param)


## arg_must_be_namespace

Default severity: `error`

Argument must be a namespace (`ref`).

```
function foo(ref*) ( ref.bar = 1; );
foo(0); // 0 is not a namespace
```

## arg_never_read

Default severity: `warning`

Argument is never read.

```
function foo(bar) ( 0 );
```

## discarded_param

Default severity: `warning`

A function with no arguments can also be called with one argument, which ends up being discarded.

```
function foo() (0);
foo(1); // 1 is discarded
```

## duplicate_argument

Default severity: `warning`

Argument appears multiple times in function definition.

```
function foo(bar, bar) (0);
```

```
function foo() local(bar) local(bar) (0);
```

## duplicate_modifier

Default severity: `style`

A modifier is defined multiple times.

```
function foo() local(a) local(b) (0);
```

## empty_modifier

Default severity: `silent`

Empty modifier (other than `global`) in a function definition.

```
function foo() local() (0);
```

## fully_shadowed_argument

Default severity: `warning`

Modifier argument is fully shadowed by a function argument.
Note: Function arguments that are named `this` or that start with `this.` are not reachable as they are shadowed by the `this` keyword.

```
function foo(a) local(a) (0);
```

## gfx_blit_draws_nothing

Default severity: `warning`

`gfx_blit()` is called with 1 or 2 parameters. This compiles, but draws nothing: `scale` and `rotation` are required.

```
gfx_blit(0, 1); // Draws nothing
gfx_blit(0, 1, 0); // Draws image 0
```

## global_never_read

Default severity: `warning`

A variable is never read. Note that a variable defined as `_` will be ignored by this lint.


## global_never_written

Default severity: `warning`

A variable is never written. Note that a variable defined as `_` will be ignored by this lint.

## implicit_parens

Default severity: `style`

Function definition with implicit parenthesis.

```
function foo local() (
  0
);
```

## implicitly_passing_zero

Default severity: `warning`

Functions with one argument can be called with zero parameters, and the argument end up being 0.

```
function foo(bar) (0);
foo(); // Implicitly calls foo(0)
```

## import_not_found

Default severity: `error`

The import was not found. Like in REAPER, `import a/b.jsfx-inc` looks for:

1. `a/b.jsfx-inc`, then `b.jsfx-inc`, from the directory of the last file that was loaded. This is the file that
   contains the `import`, unless it already imported other ones: after `import lib/a.jsfx-inc`, the next imports are
   searched in `lib/`
2. `a/b.jsfx-inc` in the REAPER `Effects` directory
3. any file named `b.jsfx-inc` (ignoring case) in the `Effects` directory and its subdirectories

If this fails, `jsfx-lint` also looks next to the file that contains the `import`, as the effect may not be installed in the
`Effects` directory yet.

```
import non_existing.jsfx-inc
```

## import_unreadable

Default severity: `error`

The import was found, but it could not be read (e.g. it's not valid UTF-8, or access is denied). The rest
of the code is still linted, without this import.

## import_without_section

Default severity: `error`

The imported file has no `@init` or other section, so REAPER shows an error. Code must be in a section, even in imports.

```
// helpers.jsfx-inc, without `@init` before the function
function helper() (1;);
```

## inaccessible_global

Default severity: `error`

Accessing a variable from a function with a `global` modifier that is empty or that doesn't contain said variable.

```
function foo() global() local(a) (
  a = beat_position;
);
```

```
function foo() global(a) (
  a = beat_position;
);
```

## incompatible_contexts

Default severity: `warning`

Function uses variables or calls functions with incompatible contexts.

```
function foo() (
  spl0 = 1; // only valid in @sample
  gfx_rect(0, 0, 100, 100); // only valid in @gfx
);
```


## inconsistent_casing

Default severity: `style`
A variable or function called with different casing throughout the file.

```
function foo() (0);
FOO();
```

```
bar = 1;
baz = BAR;
```


## invalid_lhs_assignment

Default severity: `error`

The left-hand side of the assignment is not assignable.

```
(1 + 1) = 1;
floor(1) = 1;
```

## looks_like_slider_n

Default severity: `warning`

A `sliderN` variable with `N` greater than 256 or `N` equal to 0.

```
a = slider0;
a = slider257;
```

## loop_as_condition

Default severity: `warning`

A `while` or `loop` used as a condition. This is usually a `?` between a `while` and its body. The `while` then has no body, so it only evaluates its condition, until it's false or the maximum number of iterations is reached. What follows runs once at most.

```
while (i < 10) ? (
  i += 1;
);
// Should be: while (i < 10) ( i += 1; );
```

## loop_as_r_value

Default severity: `warning`

A loop used as the right-hand side of an assignment.

```
a = while(i < 10) (
  i += 1;
  i
);
// While always return 0, Loops always return 1.
```

## malformed_filename

Default severity: `warning`

A `filename:` line should have an index, starting from 0 and in order, and a name. Spaces before the index are not allowed.

```
filename:kick.wav // Should be `filename:0,kick.wav`
```

## mixed_and_or

Default severity: `warning`

`a || b && c` without parentheses. `&&` and `||` have the same precedence, so it means `(a || b) && c`, unlike in most languages.

```
x = a || b && c;   // Same as (a || b) && c
x = a || (b && c); // Same as in C
```

`a && b || c` is not reported, as it's `(a && b) || c` everywhere.

## object_access_unused

Default severity: `warning`

A value accessed on a `instance`/`this`/`ref` is not accessed anywhere else.

```
function foo() ( this.bar = 1; );
object.foo(); // Sets object.bar to 1
// ... code not using object.bar
```

```
function foo(ref*) ( ref.bar = 1; );
foo(object); // Sets object.bar to 1
// ... code not using object.bar
```

```
function foo() instance(bar) ( bar = 1; );
object.foo(); // Sets object.bar to 1
// ... code not using object.bar
```

## overwriting_arg

Default severity: `warning`

An argument is always overwritten before being read, so the value given by the caller is never used. It might be a
`local()`.

```
function foo(a, tmp) (
  tmp = a * 2; // tmp should be in local()
  tmp + 1;
);
```

Arguments that are only overwritten in some cases are not reported:

```
function foo(a) (
  a < 0 ? a = 0;
  a;
);
```

## overwritten_memory_write

Default severity: `warning`

Memory that is written, then written again at the same address without being read in between, so the first value is lost. The address can be written in different ways, e.g. if two buffers start at the same place.

This only looks at consecutive statements, and nothing is reported if the first value could be read.

```
left = 0;
right = 0; // Same buffer as `left`
left[0] = 1;
right[0] = 2; // Overwrites `left[0]`
```

## param_count

Default severity: `error`

A function is called with too many or too few parameters.

```
foo = abs(1, 2);
gfx_rect(1);
```

## parse_error

Default severity: `error`

The parser encountered an error or unexpected token. Example:

```
a (= 1;
```

## partially_shadowed_argument

Default severity: `warning`

An argument present both in the arg list and in a modifier is partially shadowed.

```
function foo(a) instance(a) (
  _ = a; // Here the argument is used
  _ = a.bar; // Here the instance is used
  0
);
```

## preprocessor_error

Default severity: `error`

A `<? ?>` block has an error, is unterminated, or takes too long to run (e.g. an endless loop). The rest of the file is not
linted, as it may depend on the generated code.

```
<? x = (1; ?>
```

## read_unreadable

Default severity: `warning`

Reading a non-readable variable.

## ref_arg_in_incompatible_modifier

Default severity: `error`

Ref args (`arg*`) are only allowed in a `global` or `globals` modifier.

```
function foo() local(bar*) (0);
```

## sample_section_without_audio_io

Default severity: `warning`

A @sample section without audio input/output. The code should be moved to the @block section.

```
@sample
gain = slider1;
```

## shadowed_slider_n

Default severity: `warning`

Sliders that are bound to a variable can't be accessed using sliderN variables.

```
slider1:foo=0<0,1,1>Foo
@init
slider1 = 2; // Will not set slider1 to 2
```

## shift_out_of_range

Default severity: `warning`

Shift by a constant that is negative or greater than 31. Shifts are on 32-bit integers, so the result is not defined.

```
flags = 1 << 40;
```

## slider_invalid_identifier

Default severity: `warning`

Slider identifier is not a valid EEL2 identifier. It must start with an alphanumeric character or '_', and can only contain letters, numbers, commas and underscores.

```
slider1:gain-db=0<0,1,1>Gain dB
```

## slider_labels

Default severity: `warning`

Sliders with labels should have their minimum equal to 0, their step equal to 1, and their maximum equal to the number of
labels.

```
slider1:0<0,3,1{One,Two}>Foo // Maximum should be 2
```

## slider_out_of_range

Default severity: `warning`

A slider is set to a value above its maximum or below its minimum.

```
slider1:0<0,1,1>Foo
@init
slider1 = -1; // Below minimum
slider1 = 2; // Above maximum
```

## slider_over_max_id

Default severity: `error`

A slider is defined with an id greater than 256.

```
slider257:1<0,1,1>foo
```

## slider_parser

Default severity: `warning`

The slider parser encountered an error. This can happen if the slider definition is malformed.

```
slider1:0<0,text,1>Foo
slider1:0<0,1,1{One,Two>Foo
```

## slider_without_description

Default severity: `warning`

Slider without a description. REAPER ignores it: there is no parameter, and its variable is not set to the default value. To only hide a slider, start its description with `-`.

```
slider1:foo=5<0,10,1> // `foo` is 0, not 5
slider2:bar=5<0,10,1>-Bar // Hidden, but `bar` is 5
```


## sprintf_params

Default severity: `error`

`sprintf` is called with the incorrect number of arguments.

```
sprintf(#str, "%d %d", 1);
```

## string_arg_in_local_mod

Default severity: `error`

`#strings` are not allowed in the `local()` modifier.

```
function foo() local(#str) (0);
```

## string_handle_comparison

Default severity: `warning`

`#string` compared with another string using an operator like `==`. This compares the indexes of the strings, not their text: use `strcmp()`.

```
#str = "abc";
#str == "abc" ? foo();             // Never true
strcmp(#str, "abc") == 0 ? foo(); // Compares the text
```

Identical literals have the same index, so this is not reported:

```
state = "press";
state == "press" ? foo();
```

## too_many_params

Default severity: `error`

A function is defined with too many parameters. The maximum is 40.

```
function foo(p1, p2, ... p42, p43) (0);
```

## unchanged_slider_notified

Default severity: `warning`

`sliderchange()` or `slider_automate()` called with the mask of sliders that the effect never modifies. Functions that are never called are ignored. The mask of `sliderN` is `2 ^ (N - 1)`. The slider variable can also be used instead of a mask.

```
slider8 = 1;
sliderchange(64); // This is slider7. Should be 128, or slider8.
```

## unknown_function

Default severity: `error`

The called function doesn't exist.

## unknown_option

Default severity: `warning`

Option that does not exist. It is ignored.

```
options:nope
```

## unknown_section

Default severity: `error`

`@section` other than `@init`,  `@sample`, `@serialize`, `@block`, `@gfx`, or `@slider`.

## unknown_slider

Default severity: `error`

Accessing a slider that is not defined.

## unnecessary_comma

Default severity: `style`

Unnecessary comma(s) in function/modifier argument list. Note: trailing commas are allowed.

```
function foo(bar,, baz) (0);
```

## unnecessary_semicolon

Default severity: `style`

Unnecessary semicolon(s) in a function body.

```
@init
a;;
b;
```

## unreachable_code

Default severity: `warning`

Code never runs, because a condition is always true or always false. Values are only followed inside a section or a
function body: a variable set in `@init` is not considered constant in `@block`.

```
a = 10 + 2;
a ? (
  b = 1;
) : (
  b = 2; // Never runs
);
```

```
0 && foo();
while (0) ( foo(); );
loop(0, foo());
```

## unreachable_function

Default severity: `error`

A function is unreachable because it is shadowed by the `loop` or `while` keywords.

```
function loop(foo, bar) (0);
```

```
function while() (0);
```

```
function while(foo) (0);
```

## unused_function

Default severity: `warning`

A function is never called.

## unused_modifier_arg

Default severity: `warning`

A modifier argument is never used.

```
function foo() local(unused) ( 0 );
```

```
function foo() global(unused) ( 0 );
```

## unused_slider

Default severity: `warning`

A slider is never read or written to.

## useless_expression

Default severity: `warning`

An expression doesn't have any side effects.

```
@init
function foo() (
  1 + 1; // This expression does nothing
  0;
);
```

## useless_object

Default severity: `warning`

A function does not need to be called on a pseudo-object.

```
function foo() ( 0; );
bar.foo();
```

## useless_ref_arg

Default severity: `style`

An argument does not need to be `ref`.

```
function foo(a*) ( b = a; );
```

## write_to_non_writable

Default severity: `warning`

Writing to a non-writable variable.

```
beat_position = 10;
```

## wrong_context

Default severity: `warning`

A variable or function is used in the wrong context.

```
@init
spl0 = 1; // spl0 can only be used in @block or @sample
```

## wrong_section_param

Default severity: `error`

`@section` (except `@gfx`) with parameters. `@gfx` with more than 2 parameters (or only 1).`@gfx` with non-integer params.

```
@gfx 10 20 30
```

```
@init 10 20
```

```
@gfx 10 a+b
```
