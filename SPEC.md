# hkl language specification (draft 0)

Status: the compiler is written in hkl (`src/`) and compiles itself. `bootstrap.ps1`
builds it with clang alone; `build\hklc run examples/hello.hkl` then compiles a program
to LLVM IR, builds it with clang and runs it. See "The compiler" near the end.

## Purpose

hkl stands for Hyper Kepler Language. The name is written `hkl`.

hkl should feel like C, with the memory model and ideas that made Rust
successful. It is a compiled, statically typed systems programming language.

Guiding rules:

- Small and explicit: no hidden allocation, no exceptions, no implicit copies of owning values.
- Memory safe outside `unsafe`: no use-after-free, no double free, no aliased mutation.
- Keywords over sigils (`ref`, `borrow`, `move` instead of `&`, `&mut`).
- Declarations are type-first, as in C.

## Lexical rules

- Type names start with an uppercase letter; values, functions and modules start lowercase.
  Built-in types (`int`, `float32`, `failable`, ...) are keywords. This keeps `Foo<Bar> x`
  unambiguous against `a < b > c`.
- Statements end with `;`.
- Comments: `// line` and `/* block */`.
- Paths use `::` (`Shape::Circle`, `std::io`).

## Primitive types

| Kind | Types | Notes |
|---|---|---|
| Signed integers | `int8`, `int16`, `int32`, `int64` | `int` means `int64` |
| Unsigned integers | `uint8`, `uint16`, `uint32`, `uint64` | |
| Floats | `float16`, `float32`, `float64` | `float` means `float64` on all platforms; `float128` and `float256` are reserved for later |
| Other | `bool`, `char` (Unicode scalar), `void` | |

- No implicit narrowing conversions; use `as`.
- Numeric literals adapt to the type they are used with.
- Integer overflow traps in debug builds.

- A character written out, like `'a'`, can stand where a whole number is wanted; it is
  then the number of the character: `uint8 b = 'a';`, `b == '"'`, `b - '0'`,
  `const uint8 quote = '"';`, and as a case of a `switch by` over a number. For the
  8-bit types it has to be a character that is a single byte in a text, so `'é'` does
  not fit a `uint8`. This is for working with the bytes of a text. A value of type
  `char` is not a number; it is turned into one with `as`.

## Compound types

- `String`: owned UTF-8 text. `str`: borrowed view.
- `T[N]`: fixed-size inline array. `T[]`: borrowed slice. `List<T>`: growable list.
- `ptr<T>`: raw pointer, usable only in `unsafe`.
- `heap<T>`: owning pointer to a heap allocation.

## Type declarations

```
type Vec2 {
    float32 x;
    float32 y;
}

enum Shape {
    float32 Circle,               // payload type first, then variant name
    Vec2 Rect,
    Empty,                        // no payload
    (float32, float32) Ellipse,   // several values
}

type List<T> { ... }
```

- Each enum variant is a type in its own right (`Shape::Circle`).

## Variables and mutability

- Immutable by default; `mut` opts in.
- `new T(args)` calls the constructor. It has nothing to do with allocation.
- A type without a constructor gets an automatic one that takes its fields in order.
- A custom constructor is a function named `new` in an `extend` block. It may fail:
  `Memory! new(copy int size) { ... }`, called as `new Memory(1024)?`.
- A custom constructor replaces the automatic one. Inside the type's own `extend` blocks,
  a value is built field by field: `Memory { data = data; size = size; }`. Every field must
  be given. Directly in the condition of `if`, `while` or `switch by` it needs parentheses.

```
Vec2 a = new Vec2(1.0, 2.0);
mut int count = 0;
```

## Constants and type aliases

```
const int width = 4;
const int cells = width * 8;
const str greeting = "hi";

type Grid = int[cells];
type Compare = function<bool(ref int, ref int)>;
type Pair<T> = (T, T);
```

- `const Type name = value;` is a module-level value that is worked out when the
  program is compiled. Its type is a number, `bool`, `char` or `str`. The value is made
  of literals, other constants, arithmetic, comparisons and `as`; anything else, like a
  call, is an error. A value that does not fit the declared type is an error too.
- A constant is a value, not a place: it is used without a passing mode, cannot be
  assigned to, and a variable or a parameter cannot take its name. That holds where
  the constant can be seen: a constant this file may not use (`private` to another
  file, or not `public` in another package), or one in a module this file does not
  import, leaves the name free.
- The length of an array type may be a constant: `int[cells]`.
- `[value; count]` is an array with `count` places that all hold `value`:
  `int[cells] grid = [0; cells];`. The count is a whole number, a constant, or
  arithmetic on those. The value is copied into every place, so its type must be one
  that can be copied.
- A generic parameter can be a number: `type Lanes<T, const int count> { ... }` is used
  as `Lanes<float32, 4>`. The argument is a whole number that is not negative, a
  constant (`Lanes<float32, width>`, `Lanes<float32, geo::size>`), or a number parameter
  of the code around it: `Lanes<T, count> again<T, const int count>(ref Lanes<T, count> l)`.
  A call works the number out from its arguments, as it does a type. `Lanes<int, 4>`
  and `Lanes<int, 8>` are different types. A type is given where the declaration asks
  for a type, and a number where it asks for a number; anything else is an error that
  says which argument is wrong.
- In the code it belongs to (a generic function, the methods of an `extend<T, const int
  lanes>` block, and closures in them), a number parameter is also a value: an `int`
  that is a constant, like a module-level `const`. It works in arithmetic, comparisons
  and conditions, as a range (`for (int i in 0..lanes)`), as an argument, in `format`,
  as the count of `[value; lanes]`, and as the length of an array type, `T[lanes]`.
  `[value; lanes] as Vector<T, lanes>` makes a vector of those lanes, and `size_of::<
  Vector<T, lanes>>()` is known. Each instance has its own number written into the
  code, so a loop over `0..lanes` runs a known number of times. The parameter is not a
  place: it cannot be given another value or passed with `borrow` or `move`, no
  variable or parameter of that code takes its name, and the name is unknown outside
  that code.
- `type Name = Type;` gives a type another name. The alias and the type are the same
  type everywhere: `Grid` is `int[32]`. An alias may have generic parameters, and
  `Alias::Variant` and `new Alias(...)` work where the alias names an enum or a type.
- Both can be `private` or `public`, and are imported like any other name.
- In a `switch by` pattern, a lone name that is a constant this file can see stands
  for the constant's value: the arm matches when the value equals it, as if the value
  were written there (`limit => ...`, `Shape::Circle limit => ...`, `some limit => ...`).
  This holds for constants of every kind: numbers, `str`, `char` and `bool`. Any other
  lone name, also one of a constant that this file cannot see, is a new name for the
  value.

## Text with values in it

```
import std::io;
import std::string;

String line = format "total: {total}, average: {total / count}";
println(ref format "{name} has {(ref items).len()} items");
```

- `format "..."` makes a new `String`. What stands between `{` and `}` is an expression;
  its value is written into the text. `{{` and `}}` are braces. The word `format` is
  what says that a `String` is made here: nothing is allocated without it.
- A value can be written if its type implements `Show` from `std::string`:
  `void show(ref self, borrow String out)`. The numbers, `bool`, `char`, `str` and
  `String` do. A type of your own implements it to be usable between the braces.
- The values are read, not taken: a variable used between the braces needs no mode and
  is still there afterwards.
- A reference to a `String` can be passed where a `ref str` is wanted, so
  `println(ref name)` and `println(ref format "...")` work without `as_str()`.
- There are no widths or number formats yet: `{x}` writes the value in its usual form.
- What a program prints is collected in a buffer of the runtime and sent out when the
  buffer is full, when the program ends, before anything goes to the error output and
  before input is read. Output and error output therefore keep their order.

## Files in the program

```
const str help = embed "help.txt";
print(embed "banner.txt");
```

- `embed "name"` is the content of a file as a text, read when the program is
  compiled. The program then carries the content with it and needs the file no more.
- The name is looked for beside the file that `embed` is written in. It is written
  out as a text; it cannot be worked out.
- The content is a `str` like any text literal. A file that cannot be read is an
  error where the `embed` is.

## Operators on your own types

```
extend Vec2 with Add {
    Vec2 add(ref self, ref Vec2 other) {
        return new Vec2(self.x + other.x, self.y + other.y);
    }
}

Vec2 c = a + b;
c += a;
```

- `+`, `-`, `*`, `/` and `%` on a type of your own call the method of a built-in
  interface: `Add.add`, `Sub.sub`, `Mul.mul`, `Div.div`, `Rem.rem`, each declared as
  `Self name(ref self, ref Self other)`. Unary `-` calls `Neg.negate(ref self)`.
- Both sides have the same type and the result has it too. Both sides are read, not
  taken: `a + b` leaves `a` and `b` as they were.
- `a += b` is `a = a + b`; the old value of `a` is released.
- The numbers implement these interfaces, so generic code can ask for them:
  `T sum<T: Add>(ref T a, ref T b) { return a + b; }` works for `int` and for `Vec2`.
- `==` and `<` have their own interfaces, `Equal` and `Ordered`, described further down.

## Allocation

The compiler never chooses the heap silently.

| Form | Meaning |
|---|---|
| unannotated | Inline or on the stack |
| `stack` | Guaranteed stack; compile error if impossible |
| `heap` | Guaranteed heap; the value is an owning `heap<T>` |

A recursive type without `heap` is a compile error that says to add it.

## Passing modes

Every parameter declares exactly one mode; a parameter without one is a compile
error. At a call site the mode is required when passing a named variable, and
omitted for literals and temporaries.

| Mode | Meaning | Restriction |
|---|---|---|
| `copy` | Shallow copy; caller keeps the original | Only types that own no resource |
| `deep` | Deep copy | Type must implement `Deepcopy` |
| `ref` | Shared read-only reference | |
| `borrow` | Exclusive mutable reference | Variable must be `mut` |
| `move` | Ownership transfers; caller cannot use it afterwards | |

A type is copyable when all its fields are copyable and it has no destructor.
The compiler determines this itself; there is no annotation.

A parameter that the function owns (`move`, `copy` or `deep`) can be declared `mut`
after its mode: `int total(move mut List<int> numbers)`. The function may then change
it and borrow it for changing, as a `mut` variable; the caller sees nothing of that.
A `borrow` parameter can be changed as it is, and nothing is changed through a `ref`.

```
float32 scale(ref Vec2 v, copy float32 factor) { ... }

scale(ref a, 2.0);
(borrow buf).fill();
consume(move buf);
```

## Mode blocks

A `mode` block gives variables a default mode for a whole block.

```
mode borrow {            // every variable written without a mode is borrowed
    a = b + c;           // (borrow a) = (borrow b) + (borrow c)
}

mode borrow (a) {        // only the listed variables
    mode copy (b, c) {
        a = b + c + move d;   // (borrow a) = (copy b) + (copy c) + (move d)
    }
}
```

- Without a list the block covers every variable; with a list, only those named.
- Blocks nest. The innermost block that covers a variable decides its mode.
- An explicit mode always wins over the block.
- The block mode applies to every mention of a covered variable, including the target of
  an assignment. `mode copy { a = b + c; }` therefore assigns to a copy of `a` that dies
  with the statement, and has no effect on `a`. The compiler warns about this, and about
  `(copy a) = ...` and `(deep a) = ...` in general.

## Lifetimes

- Syntax: `ref<a> T` and `borrow<a> T`. The names are checked for being declared.
- Most functions write no lifetime. The borrow checker works without them; see below.

## Borrow checking

The borrow checker runs after the type checker, one function at a time, and only rejects
programs. These are its rules.

Values:

- A variable cannot be used before it has a value (`int x;` followed by a read), or
  before it has one on every path that leads to the use.
- A variable cannot be used after it was moved away (`take(move a); look(ref a);`).
  Giving it a new value makes it usable again.
- A move on one path counts: after `if flag { take(move a); }`, `a` may have been moved.
  A path that leaves the function does not count.
- A move inside a loop is missed in the next round, so it is an error unless the
  variable gets a new value in the same round or the loop is left right after.
- An explicit `move` always moves, also for a plain number.
- A variable used as the value of a block, of a `switch by` arm, or of a `return` is
  handed on: it is moved, unless its value can simply be copied. After
  `Res picked = if flag { a; } else { b; };` neither `a` nor `b` may be used. This only
  applies where the value is used; a statement like `if flag { a; }` takes nothing.
- Only a whole variable can be moved. A part of one (`move p.first`), a loop variable and
  a name in a `switch by` arm that is a view cannot, unless the value can be copied. Use
  `deep`, `ref`, `replace`, or switch over `move` of the value.

Borrows:

- While a `borrow` of a variable is alive, the variable cannot be used in any other way.
- While a `ref` of a variable is alive, the variable cannot be changed, moved, or borrowed
  for changing. Any number of `ref`s may be alive together.
- A borrow is alive as long as something that holds it is still going to be used: it ends
  at the last use of the reference, not at the end of the block. Inside a loop it lasts
  to the end of the loop.
- Inside one call, the borrows of all arguments start together, after the arguments have
  been computed. `(borrow xs).push((ref xs).len())` is fine; `both(borrow a, ref a)` is not.
- A `for` loop keeps its collection borrowed for the whole loop, and the names in a
  `switch by` arm keep the value being switched over borrowed while they are in use.
- Views count as references: a `str`, a slice, and any type with a reference field. The
  `str` from `(ref s).as_str()` keeps `s` borrowed, so `s` cannot be changed while the
  view is in use.

How long references live:

- A function may only return a reference or view that comes from what the caller handed
  in: a `ref` or `borrow` parameter, `self`, or a view passed by value. Returning a
  reference to a local variable or to a by-value parameter is an error.
- The result of a method refers to its receiver; the result of a function may refer to
  any of its reference arguments.
- A reference cannot be stored in something that lives longer than the value it points
  at: `(borrow names).push((ref s).as_str())` is an error when `s` dies before `names`.
- A reference cannot be pointed somewhere else. Assigning to a `ref` or `borrow` variable,
  or to a field of that type, writes through it.
- A function declared `ref T f(...)` cannot return a temporary: `return new Res(1);`.
- Nothing may refer to a temporary after its statement. Storing a view of one in
  something that lives on (`(borrow names).push((ref text()).as_str())`), assigning it to
  an existing variable, returning it, or using it as the value of a block is an error.
  Declaring a new variable is fine, because that keeps the temporary for the block.
- A value that owns a resource cannot be taken out through a reference: with
  `ref Res a`, both `take(move a)` and `Res mine = move a;` are errors. Use `deep`, or
  pass the reference on. A value that owns nothing is simply copied out. For a generic
  `T` this is checked where the function is used.

Limits:

- Borrows are tracked per field: `borrow a.x` and `ref a.y` can be held side by side,
  and so can two fields of `self`. Borrowing a field is in the way of borrowing,
  changing or moving the whole value, and the other way round. The elements of an
  array or a list are not told apart: `xs[0]` and `xs[1]` count as all of `xs`.
- What is behind a `ptr<T>` is not tracked. `unsafe` code is responsible for it.
- A generic `T` is assumed not to be a reference when its uses are checked.

## Functions and blocks

```
float32 area(ref Shape s) {
    return switch by s {
        Shape::Circle r  => { 3.14159 * r * r; }
        Shape::Rect size => { size.x * size.y; }
    };
}
```

- Return type first, then name.
- Blocks are expressions; the value of a block is the value of its last statement.
- `switch by` must be exhaustive. An arm `Variant name => ...` binds the payload;
  `Variant (a, b) => ...` binds several values; `Variant => ...` binds nothing.
  `default => ...` is the catch-all arm.
- `for` is always a for-each: `for (int index in 0..n) { ... }`. The loop variable is declared
  with its type and is immutable like any other variable; `for (mut T x in ref xs)` opts in.
  A variable used as the collection needs a mode: `for (uint8 b in ref bytes)`.
- Control flow: `if`, `else`, `while`, `for`, `break`, `continue`, all usable as expressions.

## dynamic

`dynamic<...>` asks the compiler to generate one specialised copy of the code
per enum variant, the way generics do per type. It trades compile time for
run time.

- As a parameter: `float32 area(ref dynamic<Shape> s)` compiles to one function per variant.
  A caller that knows the variant statically calls the specialised function with no branch;
  otherwise it branches once and then calls it.
- As a local: `dynamic<Shape::Circle, Shape::Rect> x = s;` branches once at that line and
  compiles the rest of the function once per variant.
- `dynamic<Shape>` is shorthand for all variants of `Shape`.

## Function values

A function can be used as a value: stored, passed to another function, and called.

```
int double(copy int n) { return n * 2; }

int apply(copy function<int(copy int)> f, copy int value) {
    return f(copy value);
}

function<int(copy int)> chosen = double;
show(apply(double, 21));
show(chosen(4));
(borrow numbers).sort_by(descending);
```

- The type is `function<Result(mode Type, ...)>`: the result first, then the passing mode
  and type of each parameter, as in a declaration without the names.
- The name of a function without a call is that function as a value. Two function types
  fit only if results, modes and types are the same.
- A function value is called like a function. One held in a field is called as
  `(button.on_press)(50)`.
- Function values can be compared with `==`, and copied freely.
- A generic function and an `extern` function cannot be used as values; wrap them in an
  ordinary function.

### Closures

A closure is a function written where it is used. It is a function value like any other.

```
int limit = 5;
mut int total = 0;

List<int> small = keep(ref numbers, function bool(copy int x) with (copy limit) { return x < limit; });
each(ref numbers, function void(copy int x) with (borrow total) { total += x; });

function<int(copy int)> square = function int(copy int x) { return x * x; };
```

- It is written `function Result(parameters) with (captures) { body }`: a declaration
  without a name. The result may carry a mode, as in `function ref Item(...)`.
- The body sees its parameters, what it captures, and everything at module level. A
  variable of the function around it is out of reach unless it is listed after `with`.
  Nothing is captured silently.
- Each capture says how: `copy name` takes the value as it is now, `ref name` reads the
  variable, `borrow name` may change it. `self` can be captured the same way. Inside the
  body the name behaves like a parameter passed with that mode. A closure cannot own a
  value, so there is no `move` or `deep` capture.
- No memory is allocated. What a closure captures is kept in the function that makes it,
  so a closure that captures something cannot leave that function: it cannot be returned,
  and one made inside a loop cannot be kept past the round of the loop that made it. It
  can be passed down to any function that is called. A closure that captures nothing is
  a plain function and can go anywhere.
- A variable captured with `ref` or `borrow` stays borrowed for as long as the closure is
  used, by the same rules as a reference: while a closure holds `borrow total`, `total`
  cannot be read or changed directly.
- A closure made with `heap` owns what it captures and can go anywhere:

  ```
  heap<function<String(ref str)>> make_greeter(move String greeting) {
      return heap function String(ref str name) with (move greeting) {
          return format "{greeting}, {name}!";
      };
  }

  heap<function<String(ref str)>> hello = make_greeter(new String("Hello"));
  println(ref hello("hkl"));
  ```

  `heap` in front of the closure says that an allocation is made; the captured values
  live in it, and it is freed, with what it took over, when the `heap<function<...>>`
  dies. Such a closure may capture with `move`: the value is the closure's from then
  on and can be read inside, not moved out again, because the body may run many times.
  It is called like a function. `*boxed` is the plain function value, for passing to
  something that takes a `function<...>`; it is only good while `boxed` is. `ref` and
  `borrow` captures are still followed by the borrow checker, so a `heap` closure that
  refers to a local variable cannot leave its function either.
- In the generated code a function value is a pair: a pointer to the code and a pointer to
  what was captured, which the code takes as a hidden first argument. For a plain
  function the second pointer is null.

## Optional values and errors

| Sugar | Long form | Meaning |
|---|---|---|
| `T?` | `failable<T>` | A `T` or nothing |
| `T!` | `errorable<T, Error>` | A `T` or a built-in `Error` |
| `T!E` | `errorable<T, E>` | A `T` or a custom error `E` |

- There is no null.
- `Error` is a built-in enum: `OutOfMemory`, `NotFound`, `PermissionDenied`,
  `InvalidArgument`, `Io`, `Cancelled`, `Closed`, `AlreadyExists`, `TimedOut`,
  `ConnectionRefused`, `ConnectionLost`, `AddressInUse`, `InvalidData`, `Unsupported`.
- Postfix `?` on an expression propagates the failure to the caller.
- `switch by` looks inside instead of passing the failure on. A `T?` has the cases `some`
  and `none`; a `T!` has `ok` and `error`. A name after the case stands for the value it
  carries. Both cases must be handled, or a `default` given.
- A pattern can hold patterns. What follows a variant or a case is a name, `_`, a
  literal, or another variant or case: `Maybe::Just Shape::Circle r`, `Token::Number 0`,
  `some 4`, `ok Shape::Empty`, `Tree::Branch (Tree::Leaf a, right)`. A value in a
  `heap<T>` is matched as the `T` it holds. A name alone as a whole arm takes everything
  else, like `default`, and names it.
- Arms are tried in the order written. Every case must be handled by the arms taken
  together: `Maybe::Just true` and `Maybe::Just false` cover `Maybe::Just`, while
  `Token::Number 0` alone does not cover `Token::Number`.

```
switch by divide(a, b) {
    ok value  => { show(value); }
    error why => { println("failed"); }
}

int size = switch by find(items, 3) {
    some index => index,
    none       => 0,
};
```

- `some`, `ok` and `error` are only special at the start of a `switch by` arm; elsewhere
  they are ordinary names.
- What a name in an arm is depends on how the value is switched over:
  - `switch by x` or `switch by ref x`: each name is a `ref` to what it names inside
    the value. It can be read, passed on and, where the value comes from the caller,
    returned; it can be neither changed nor taken.
  - `switch by borrow x`: each name is a `borrow` of what it names. Assigning to the
    name, or to a field of it, changes the value itself: `Kind::Closure c => { c.owning = true; }`.
    While the names are in use, `x` cannot be used in any other way.
  - `switch by move x`, or over a value that nothing else keeps (the result of a call,
    a new value): the names own what they name and can be handed on with `move`.
    What the arm that matches gives no name is released, and `x` cannot be used
    afterwards. A value whose type has its own `drop` is not taken apart this way.
- `replace(borrow place, value)` puts a new value in a place and hands back the one that
  was there. It is how a value is taken out of a field or an element, where something
  has to stay: `List<Diag> found = replace(borrow parser.diags, new List<Diag>());`.
- When `?` crosses from one error type to another, the target type must implement the
  built-in `From<E>` interface; `?` calls it. Without it, the mismatch is a compile error.

```
int! main() {
    mut Memory buf = new Memory(1024)?;
    return 0;
}

extend ConfigError with From<Error> {
    ConfigError from(move Error e) { return ConfigError::FileProblem(e); }
}
```

## Interfaces and extensions

`interface` declares a set of methods (Rust's trait). `extend` adds methods to
a type, or implements an interface for it.

```
interface HasArea {
    float32 area(ref self);
}

extend Shape with HasArea {
    float32 area(ref self) { ... }
}

extend Vec2 {
    float32 length(ref self) { ... }
}
```

- Generics are monomorphised and bounded by interfaces: `T max<T: Ordered>(copy T a, copy T b)`.
- Built-in interfaces: `Drop` (destructor), `Deepcopy` (enables `deep`), `From<E>` (error conversion).
- `extend Player with Deepcopy auto;` asks the compiler to generate the implementation.
  A deep copy reaches through what a value holds: a `heap<T>` gets an allocation of its
  own, and a `T?`, `T!E`, tuple or array has its parts copied.
  It requires every field to implement `Deepcopy`. Write the body by hand for special cases.
- `auto` works with every built-in interface. User interfaces can support it too, by
  defining how their automatic implementation is generated (syntax still to be designed).

## `auto` for your own interfaces

```
interface Weight {
    int weight(ref self);

    auto int weight(ref self) {
        mut int total = 0;
        for field in self {
            total += (ref field.value).weight();
        }
        return total;
    }
}

type Player { String name; int hp; }
extend Player with Weight auto;
```

- `auto` in front of a method in an interface says how `extend Type with Interface
  auto;` writes that method for a type. It is the `auto` version of the method with
  the same name, and has the same parameters and result.
- `for field in self { ... }` stands for its body once for every field of the type, in
  the order they are declared. Inside, `field.value` is that field of `self` (a place,
  so it takes a mode like any other) and `field.name` is its name as a `str`. The name
  before `in` is yours to choose.
- `type_name` is the name of the type as a `str`. For an enum, the loop runs over what
  the variant the value is in carries (`field.name` is "0", "1", ...), and
  `variant_name` is the name of that variant; for a `type` it is empty.
- The written method is checked like one you wrote yourself. If a field cannot do what
  the body asks of it, the message is shown at the `extend ... auto;` line and names
  the field: "a `ptr<int>` has no method named `show`, in what `auto` writes for the
  field `raw` of `Handle`".
- A method of the interface that has a body is used as it is. One without a body and
  without an `auto` version means the interface cannot be implemented with `auto`.
- `Show` from `std::string` has an `auto` version: `extend Player with Show auto;`
  makes `format "{player}"` give `Player { name: Ann hp: 10 }`, and an enum
  `Shape::Circle { 0: 3 }`.

### A type made of parts

```
interface Part {
    void update(borrow self) {}
}

interface Parts {
    void update(borrow self);
    void each(borrow self, copy function<void(borrow Part)> visit);

    auto void update(borrow self) {
        for field in self {
            (borrow field.value).update();
        }
    }

    auto void each(borrow self, copy function<void(borrow Part)> visit) {
        for field in self {
            visit(borrow field.value);
        }
    }
}

type Cart { Wheel left; Wheel right; Seat seat; }
extend Cart with Parts auto;

type Vehicle<P: Parts> { int number; P parts; }
```

- This is how a type is put together from parts that are known when the program is
  compiled, where a `List<heap<Part>>` holds parts that are only known while it runs.
  The interface says with `auto` what is done with all parts; a type lists its parts
  as fields and gets the methods with one line.
- What `auto` writes calls every field as the type it is, so the calls are direct
  and the compiler can put them in line. Nothing is allocated and nothing is looked
  up.
- A field is also there under its name, with its type: `cart.left.turns`. Nothing has
  to be asked or searched for.
- Inside the loop a field fits where a value of the interface is wanted:
  `visit(borrow field.value)` hands every part on as a `borrow Part`, for code that
  does not know the types.
- Code that works for every such type takes it as a generic parameter with the
  interface as its bound: `Vehicle<P: Parts>`. It is compiled once for every set of
  parts it is used with.
- A field that cannot do what the loop asks is an error at the `extend ... auto;`
  line that names the field, as for every `auto`.
- `examples/components.hkl` shows both ways side by side.

## Values of an interface

```
interface Shape {
    int area(ref self);
    void grow(borrow self, copy int amount);
}

mut List<heap<Shape>> shapes = new List<heap<Shape>>();
(borrow shapes).push(heap new Square(3));
(borrow shapes).push(heap new Label(new String("abcd"), 2));

int measure(ref Shape shape) { return (ref shape).area(); }
measure(ref shapes[0]);
measure(ref some_square);
```

- An interface can be used as a type behind `heap`, `ref` or `borrow`: `heap<Shape>`,
  `ref Shape`, `borrow Shape`. Such a value is any value whose type implements the
  interface; which type it is is only known while the program runs. On its own an
  interface is not a type: it has no size.
- A value of a type that implements the interface fits where a value of the interface
  is wanted: `heap new Square(3)` as a `heap<Shape>`, `ref square` as a `ref Shape`,
  `borrow square` as a `borrow Shape`. A `heap<Shape>` passed with `ref` or `borrow`
  is a `ref Shape` or `borrow Shape`. Nothing is allocated by this; `heap<Shape>`
  needs a `heap` value to start from.
- In generic code, a value of a generic type fits the same way if the bounds of the
  type say that it implements the interface: with `<T: Shape>`, a `ref T` is a
  `ref Shape` and a `heap<T>` a `heap<Shape>`. Without the bound it is an error that
  names the bound to declare.
- The methods of the interface can be called on it, also the ones whose body is
  written in the interface, and the methods of the interfaces it requires: with
  `interface Component: EventHandler`, a `heap<Component>` has the methods of
  `EventHandler` too, and of what that requires in turn. A method cannot be called
  this way if it has generic parameters or uses `Self` besides `self`, because that
  depends on the type behind the value. Use a generic parameter `<T: Shape>` where
  those are needed.
- A `switch by` over a value of an interface asks which type is behind it. An arm
  names a type that implements the interface, and may give the value a name:

  ```
  switch by borrow shapes[0] {
      Square square => { square.side = 4; }     // a `borrow Square`
      Label => { println("a label"); }           // no name: only the question
      default => {}
  }
  ```

  - The name is a `ref` to the value as its own type under `switch by x` and
    `switch by ref x`, and a `borrow` under `switch by borrow x`. The value stays
    where it is: it cannot be taken out, so a `switch by` over `move` of a
    `heap<Shape>`, or over one that nothing keeps, is an error that says to switch
    over `ref` or `borrow` of it.
  - The type is written like any type: `Square`, `geo::Point`, `Box<int>` (a generic
    type with its arguments; `Box<int>` and `Box<bool>` are two types), an alias, or
    a generic parameter of the function, which needs the interface as a bound:
    `int count<C: Shape>(ref List<heap<Shape>> shapes)` with an arm `C found => ...`.
  - A type that does not implement the interface is an error: "`Stranger` does not
    implement `Shape`, so the value is never one".
  - No list of types is ever complete, since any file can add one: the `switch by`
    needs a `default` arm, or a lone name, which takes everything else as a value of
    the interface.
  - The arms are tried in the order written, and an arm matches only the type it
    names, not one that holds or wraps it.
- In the generated code, the table that travels with the value starts with what
  releases a `heap` value and with a mark of the type, a constant that holds the
  type's name and exists once in the program. An arm that names a type compares that
  mark. Then come the methods: the interface's own, then those of each interface it
  requires.
- A `heap<Shape>` owns its value: when it dies the value is released the way its real
  type says, and the allocation is freed.
- This is the choice between the two ways to write code for many types: a generic
  parameter is compiled once per type and calls directly; a value of an interface is
  compiled once and looks the method up in a table that travels with the value.

## Modules and packages

One file is one module.

Imports:

- `import geometry::shapes;` reads `geometry/shapes.hkl`, looked up from the root of the
  package the importing file belongs to. Each file is read once.
- A file sees its own declarations, the declarations of the modules it imports that it
  may use (see below), and what is built into the language. Importing is not passed
  on: if `a` imports `b` and `b` imports `c`, `a` does not see `c` unless it imports
  `c` itself. Using a name from a module that is not imported is an error that names
  the `import` to add.
- A declaration has one of three levels. Who may use it:

  ```
  private int helper() { ... }   // this file only
  int shared() { ... }            // the files of its package
  public int api() { ... }        // every file
  ```

  This applies to functions, types, enums, interfaces, aliases, constants,
  module-level variables, namespaces, methods and fields. `private` and `public` are
  reserved words. A declaration has at most one of them: `private public` is an error,
  and so is either word twice.
- Visibility does not replace imports: an import brings in the names that the
  importing file may use, and only those can be written with the module in front. The
  `public` ones always; those without a word if both files are of one package; the
  `private` ones never.
- A name that exists but cannot be used is an error that says why: "`helper` is
  private to its file: remove `private` to use it here" (from another package: "declare
  it `public`"), or "`shared` belongs to another package: declare it `public` to use it
  here".
- Names never clash between files: two files can each have functions, types,
  constants and module-level variables of the same name, whatever their level. Where
  an import brings in both, a plain use is an error; see below.
- An imported name is used directly: `area(...)`. It can also be written with the
  module's name in front: `shapes::area(...)`, `shapes::Rect`. That name is the last
  part of the import's path; the whole path, `geometry::shapes::area(...)`, is not
  another way to write it.
- Two imported modules may both have a declaration of the same name that this file may
  use. Importing both is fine; a use without a name in front is an error, and says
  which ones to choose from: `circles::area(2)`. A file's own declaration wins over
  imported ones, without a message. Helpers that two files of one package keep to
  themselves are best made `private`, so that they never meet.
- `import geometry::shapes as geo;` gives the module another name: `geo::area(...)`. The
  names are still usable directly; only the name in front changes.
- `import geometry::shapes::{area, Rect};` takes only the listed names: functions, types,
  constants, module-level variables, interfaces or namespaces. The others cannot be
  used, and the module's name cannot be put in front of the listed ones either.
- Each file is a namespace; see "Namespaces" for the rules of names with a namespace in
  front.
- A method that implements an interface is reachable wherever the interface is.
- A type with a field that a file may not use can only be made with `new` where all its
  fields can be used: a `private` field keeps it to its own file, a field without a
  word to its own package. A constructor that the file may use works anywhere.
- Error messages name the file they point into.

Packages:

- A package is a directory with a file `hkl.toml`. The package of a file is the nearest
  directory, going up from the file, that has one. Without any, the directory of the main
  file is the package, with no dependencies.
- `hkl.toml` names the package and the packages it may import from, by path:

```
name = "app"

[dependencies]
mathlib = "../mathlib"
tools = { path = "../tools" }
```

- `import mathlib::stats;` then reads `stats.hkl` in the `mathlib` package, and
  `import mathlib;` reads its `lib.hkl`.
- `hkl.toml` also says what C code belongs to the package:

  ```
  [link]
  sources = ["native/glue.c"]     # C files compiled together with the program
  libraries = ["sqlite3"]         # libraries to link with
  search = ["libs"]               # directories where libraries are looked for
  include = ["native/include"]    # directories where the C files find their headers
  ```

  Paths are relative to the package. What the packages a program imports from ask for
  is linked too.
- A package only sees its own dependencies, not those of the packages it depends on.
- Which package a file of the program belongs to follows how it is imported. The main
  file is in the main package. A module imported with a dependency's name in front is
  in that dependency's package. Any other module is in the package of the file that
  imports it. The files of the standard library, `std/builtin.hkl` included, are one
  package.
- There are no versions and no download of packages yet: a dependency is a directory.

The standard library:

- `import std::text;` reads a module of the standard library. It is part of the compiler,
  so nothing needs to be installed. Its sources are in `std/`.
- There is no prelude: nothing of the library is there without an import. A program
  that prints imports `std::io`, one that uses `List` imports `std::list`, one that
  uses `String` imports `std::string`. Using one of these without its import is an
  error that names the import to add.
- The standard library is a package of its own, so a program sees only its `public`
  declarations. Its files share their other helpers among themselves.
- Only what belongs to the language itself needs no import: `Error` (behind `T!`),
  `Equal` and `Ordered` (behind `==` and `<`) with their implementations for the
  primitive types, `Drop`, `Deepcopy`, `From`, the methods of `str` (`len`, `is_empty`,
  `byte`), `panic`, `assert`, `size_of` and `slice_of`. They are written down in
  `std/builtin.hkl`, which is not a module and cannot be imported.

| Module | What it has |
|---|---|
| `std::io` | `print`, `println`, `print_int`, `print_float`, `print_char`, `read_line`, `eprint`, `eprintln` |
| `std::container` | the interfaces of all containers: `Container`, `Sequence<T>`, `Contiguous<T>`, `Growable<T>`, `Lookup<K>`, `Associative<K, V>`, `Iterator<T>`; `collect`, `count`; see "Containers" |
| `std::list` | `List<T>`, and `Drain<T>`, which takes its elements out |
| `std::deque` | `Deque<T>`: a queue open at both ends |
| `std::set` | `Set<T>`: elements that are each there once |
| `std::sort` | `sort`, `stable_sort`, `sort_by`, `sort_by_key`, `sort_with`, `select_nth`, `is_sorted`, `lower_bound`, `upper_bound`, `binary_search`, `reverse`; the orders `Natural`, `Descending`, `ByFunction`, `ByKey` and the interface `Order<T>`; the interface `Sortable<T>`; see "Containers" |
| `std::string` | `String` with `push_str`, `push_byte`, `push_char`, `push_int`, `push_uint`, `push_float`; the interface `Show` behind `format` |
| `std::text` | `int_to_text`, `float_to_text`, `parse_int`, `starts_with`, `ends_with`, `find`, `contains`, `trim`, `split`, `join`, `concat`, `chars`, `to_upper`, `to_lower`, `is_digit`, `is_letter`, `is_space`, `String.push_int`, `str.to_string` |
| `std::fs` | whole files: `read_file`, `write_file`, `append_file`, and the same for bytes (`read_file_bytes`, `write_file_bytes`, `append_file_bytes`); `File`, a file that is open, with `SeekFrom`; `FileReader` for lines and `FileWriter`; `file_info`, `exists`, `is_file`, `is_dir`, `file_exists`; `copy_file`, `rename`, `remove_file`; directories: `create_dir`, `create_dir_all`, `remove_dir`, `remove_dir_all`, `list_dir`, `list_entries`, `walk_dir`, `current_dir`, `set_current_dir`, `temp_dir`; paths as text: `path_join`, `path_parent`, `path_name`, `path_stem`, `path_extension`, `path_with_extension`, `path_is_absolute`, `path_normalize`, `path_parts`; see "Files" |
| `std::env` | `args`, `env_var` |
| `std::process` | `exit`, `run` |
| `std::math` | the interfaces `Number`, `Signed` and `Real`; `min`, `max`, `clamp`, `abs`, `sign`, `pow_whole`; for whole numbers `gcd`, `lcm`, `modulo`, `is_power_of_two`, `next_power_of_two`, `saturating_add`, `saturating_sub`, `saturating_mul`; for `float32` and `float` alike `sqrt`, `pow`, `hypot`, `exp`, `log`, `log2`, `log10`, `floor`, `ceil`, `round`, `trunc`, `fract`, `sin`, `cos`, `tan`, `asin`, `acos`, `atan`, `atan2` (angles in radians), `to_radians`, `to_degrees`, `lerp`, `smoothstep`, `is_nan`, `is_finite`; `pi`, `tau`, `euler`; see "Numbers and space" |
| `std::time` | `now_ms`, `now_ns`, `cpu_ms`, `steady_us`, `pause`, `pause_for`; `Duration`, `Instant`, `Stopwatch`; `DateTime`, `Weekday`, `days_from_date`, `date_from_days`, `weekday_of_days`, `is_leap_year`, `days_in_month`, `local_offset`; see "Time" |
| `std::map` | `Map<K, V>` with `insert`, `remove`, `swap_remove`, `contains`, `map[key]`, `index_of`, `clear`, `len`, `is_empty`, `key_at`, `value_at`, `entries`, `drain`; the interface `Hash`, implemented for the whole numbers, `char`, `bool`, `str` and `String` |
| `std::sync` | `Atomic`, `Lock<T>`, `Channel<T>`, `Shared<T>` and `Weak<T>`, `cancelled`; see "Concurrency" and "Values with several owners" |
| `std::memory` | `Checked<T>`; `Arena`, memory handed out piece after piece and given back at once; `Pool<T>` and `Handle<T>`, values side by side under names that know when their value is gone; see "Values with several owners" and "Arenas and pools" |
| `std::simd` | `Vector<T, lanes>`, `load`/`store`, lane-wise compare and select, `sum`, `dot`, `mul_add_into` and other whole-slice helpers; see "Vectors" |
| `std::json` | `JsonValue`; `json_parse` and `json_try_parse` read a text; `json_get`, `json_item`, `json_path`, `json_len`, `json_text`, `json_int`, `json_float`, `json_bool` look into a value, and give a null value, "", 0 or false for what is not there; `json_object`, `json_array`, `json_of_...`, `json_set`, `json_push` build one; `json_to_text` writes it |
| `std::linear` | what geometry asks of a `Vector` (`dot`, `length`, `normalize`, `cross`, `distance`, `lerp`, `reflect`, `angle_to`), `vector2`, `vector3`, `vector4`, `point3`; `Matrix<T, size>` with `identity`, `transform`, `transpose`, `determinant`, `inverse`, `*`; `translation`, `scaling`, `rotation`, `rotation_x`, `rotation_y`, `rotation_z`, `look_at`, `perspective`, `orthographic`; `Quaternion<T>`; see "Numbers and space" |
| `std::random` | `Random`: a generator with a seed; `pick`, `shuffle`, `system_seed`; see "Random numbers" |
| `std::net` | `IpAddress` and `Address` (a machine, and a machine with a port), `lookup` (the addresses of a name); `Listener` and `Connection` (TCP); `Datagram` and `Packet` (UDP); see "The network" |
- `List<T>` has `push`, `pop`, `insert`, `remove`, `swap_remove`, `swap`, `truncate`,
  `append`, `retain`, `first`, `last`, `contains`, `index_of`, `clear`, `reserve`,
  `capacity`, `len`, `is_empty`, `list[i]`, `list[a..b]`, `as_slice`, `as_mut_slice`,
  `drain`, `sort` and `stable_sort` (for an ordered `T`), and `sort_by`,
  `stable_sort_by` and `reverse` (from `Sortable`). `List::with_capacity(n)` makes
  one with room for `n` elements. An empty list has no memory yet.
- `String` has `push_str`, `push_byte`, `push_char`, `clear`, `len`, `is_empty`, `as_str`,
  `==` and `<`. Text is UTF-8; `len` and positions count bytes, `chars` gives characters.
- A `Map` keeps its entries in the order they were added. A loop walks them through
  `entries()`: `for (Entry<K, V> entry in (ref map).entries()) { ... entry.key ...
  entry.value ... }`. `key_at(i)` and `value_at(i)` give single ones. `map[key]` stops
  the program if the key is missing.
- Indexing a type calls its `at` method with whatever `at` takes: a whole number for a
  list, a key by reference for a map. A `for` loop needs an `at` that takes a whole
  number, so a map is walked through its `entries()`, which is a list.
- All of it is written in hkl, the runtime included. There is no C code in the
  compiler or in a program: where something needs the operating system, it calls the
  C library (`malloc`, `putchar`, `fopen`, ...) through `extern "C"`.

## Containers

```
import std::container;
import std::list;
import std::sort;

int total<C: Sequence<int>>(ref C numbers) {
    mut int sum = 0;
    for (int x in ref numbers) {
        sum += x;
    }
    return sum;
}

mut List<int> scores = new List<int>();
(borrow scores).push(42);
sort(borrow (borrow scores).as_mut_slice());
(borrow names).sort_by(shorter);
for (String name in (borrow names).drain()) { ... }
```

Every container of the standard library is built on interfaces of `std::container`,
one on top of the other:

| Interface | What it has | Who has it |
|---|---|---|
| `Container` | `len`, `is_empty` | all of them, and `String` |
| `Sequence<T>: Container` | `at`: `xs[i]`, and `for` loops that walk the elements in order | `List`, `Deque`, `Set` |
| `Contiguous<T>: Sequence<T>` | `as_slice`, `as_mut_slice`: the elements side by side in memory | `List` |
| `Growable<T>: Container` | `push`, `pop`, `clear`, `reserve` | `List`, `Deque` |
| `Lookup<K>: Container` | `contains` | `Map`, `Set` |
| `Associative<K, V>: Lookup<K>` | `at`: `map[key]`, `insert`, `remove`, `clear` | `Map` |
| `Iterator<T>` | `next`: hands out values one by one, for `for` loops | the drains |

- Code that works on any container asks for the interface:
  `int total<C: Sequence<int>>(ref C numbers)` takes a list, a deque or a set of
  numbers. It is generated once for every type it is used with, so nothing is looked
  up while it runs. A `for` loop walks a `C: Sequence<T>` by its places, and takes
  the values of an `I: Iterator<T>` one by one.
- A type of your own that implements these interfaces works with all of it.
- An iterator hands out values that belong to whoever takes them. `drain` takes every
  element out of a `List`, `Deque`, `Set` or `Map`, in order, and leaves it empty:
  `for (T value in (borrow list).drain())`. What the loop does not take is released.
  `collect(borrow source)` takes all into a list; `count(borrow source)` counts them.
- A slice is the fastest way to walk elements, and what sorting and searching work
  on: `(ref list).as_slice()` to read them, `(borrow list).as_mut_slice()` to change
  them in their places. Nothing can be added or taken away through a slice.
- A `Deque<T>` takes and gives elements at both ends, each in the same short time:
  `push_front`, `push_back`, `pop_front`, `pop_back`, `front`, `back`, `deque[i]`
  counted from the front.
- A `Set<T>` holds each element once: `insert` says whether it was new, `remove`
  whether it was there, `contains`, and `set[i]` and `for` loops walk the elements
  in the order they were added. It is a `Map` underneath.
- A `Map<K, V>` keeps its entries side by side, in the order they were added. A table
  of slots finds them; each slot holds the place of an entry and half of its key's
  hash, so that most keys that do not match are told apart without looking at the
  entry. `map[key]` looks once. `remove` keeps the order of the others;
  `swap_remove` is quicker and puts the last entry in the place of the one taken out.
  `index_of(key)` gives the place of an entry, or -1.

Sorting and searching (`std::sort`):

- `sort(borrow xs)` sorts in the order of `<`. It is an introsort: it divides around
  the median of three elements, sorts small parts by insertion, and switches to heap
  sort for a part that was divided too often, so it never takes more than about
  n log n steps. Equal elements may change places.
- `stable_sort(borrow xs)` keeps equal elements in the order they had: it sorts short
  runs by insertion and merges them. It needs room for a copy of the elements while
  it works.
- `sort_by(borrow xs, less)` sorts with a function: `less(a, b)` says whether `a`
  belongs before `b`. `sort_by_key(borrow xs, key)` sorts by a key that can be
  ordered.
- `select_nth(borrow xs, n)` puts the element that belongs at place `n` there, smaller
  ones before it and larger ones after it: quicker than sorting when one place
  matters, like the median.
- `is_sorted`, `lower_bound`, `upper_bound` and `binary_search` work on sorted
  elements; `binary_search` gives a place as an `int?`. `reverse` turns the order
  round.
- How elements are ordered is an `Order<T>`: a type with
  `bool less(ref self, ref T first, ref T second)`. `Natural<T>` is the order of `<`,
  `Descending<T>` the other way round, `ByFunction<T>` and `ByKey<T, K>` hold a
  function. Every function above has a form that takes one, ending in `_with`:
  `sort_with(borrow xs, new Descending<int>())`. A type of your own that implements
  `Order<T>` works as well. The code is generated once for every order, so the
  natural order compares directly, without a call.
- `Sortable<T>: Contiguous<T>` is the interface of a container that can be sorted
  where it is. It gives `sort_by`, `stable_sort_by` and `reverse` as methods, written
  once in the interface; a container that implements it has them:
  `extend<T> List<T> with Sortable<T> { }`.

## Values with several owners

```
import std::sync;
import std::memory;

type Node {
    String name;
    Checked<List<Shared<Node>>> children;    // a node owns its children
    Checked<Weak<Node>?> parent;             // and looks back at its parent
}

Shared<Node> root = new Shared<Node>(...);
Shared<Node> also = (ref root).share();      // one more owner of the same node
Weak<Node> back = (ref root).weak();         // looks at it without owning it

(ref (ref root).get().children).change(function void(borrow List<Shared<Node>> list) with (ref child) {
    (borrow list).push((ref child).share());
});

switch by (ref back).share() {
    some owner => { println(ref (ref owner).get().name); }
    none => { println("the node is gone"); }
}
```

A value has one owner, and that is enough for most programs. Where a value is
reached from several places that all keep it, like the objects of a game that their
manager, their parent and the code of the game all hold, these types are for it.

- A `Shared<T>` (`std::sync`) is a value on the heap with several owners. `share()`
  gives one more owner, and the value is released when the last owner dies. `get()`
  is a `ref` to the value: the owners read it. `owners()` says how many there are,
  and `same(ref other)` whether two own the very same value.
- A `Weak<T>` (`std::sync`) looks at the value of a `Shared` without owning it, so it
  does not keep the value there. `(ref shared).weak()` makes one, `another()` one
  more. `share()` gives an owner, as a `Shared<T>?`: `none` if the last owner is
  gone. `alive()` says whether there still is an owner, `watches(ref shared)` whether
  it looks at the value that `shared` owns. Two values that own each other are never
  released; the way back from a part to its whole is a `Weak`.
- A `Checked<T>` (`std::memory`) is a value that can be changed through a `ref`, which
  is all that the owners of a `Shared` have. `read(work)` lets the function `work`
  read the value, `change(work)` lets it change the value. The rule that a value is
  changed from one place at a time still holds: it is checked while the program runs,
  and a `change` of a value that is being read or changed stops the program, as does
  a `read` of one that is being changed. `in_use()` asks beforehand. `swap` and `set`
  put a new value in, and `get()` gives a deep copy.
- One task has all of a `Checked`; it cannot be shared between tasks. What tasks
  change together goes into a `Lock`.
- Counting the owners costs next to nothing while only one task runs: the counts of
  `Shared` and `Weak`, and the count of what is allocated, are kept the plain way
  while no other task runs, and as a whole (like an `Atomic`) while one does. A
  program that runs an `invoke for` now and then counts the plain way again once its
  parts are done.
  The built-in `count_add`, `count_load` and `count_claim` do this, for types that
  keep such a count themselves. A thread that C code starts on its own is not known
  to hkl: what it calls must not touch a `Shared` of the program.
- A `Cell<T>` holds a value that can be copied, like a number: `get()` gives a copy
  and `set` puts a new value in, without any check, because nothing can refer into
  it. It is the type everything above is built on.

## Arenas and pools

```
import std::memory;

mut Arena frame = new Arena(65536);
borrow Particle spark = (ref frame).put(new Particle(0.0, 1.0));
float32[] weights = (ref frame).slice(64, 0.0);
// ... the work of one frame ...
(borrow frame).reset();                       // everything is given back at once

mut Pool<Ship> fleet = new Pool<Ship>();
Handle<Ship> flag = (borrow fleet).insert(new Ship(...));
fleet[flag].hull -= 10;
(borrow fleet).remove(copy flag);
(ref fleet).contains(copy flag);              // false: the handle knows
```

Most values are an allocation of their own, or a place in a list. These two types
(`std::memory`) are for the other cases.

- An `Arena` hands out memory piece after piece, each right behind the last, and
  gives it all back at once: with `reset`, or when the arena dies. Handing out a
  piece takes a few instructions. It takes its memory from the system in blocks of
  the size given to `new Arena(bytes)`; `reset` keeps the largest block, so an arena
  that is reset every frame soon asks the system for nothing.
- `put(value)` puts a value into the arena and gives a `borrow` of it. `slice(count,
  value)` gives `count` places side by side that all hold `value`. `text(content)`
  gives a copy of a text. `used_bytes()` says how much was handed out.
- What an arena hands out refers to the arena. While any of it is in use, the arena
  cannot be reset, moved or released: "`arena` cannot be borrowed for changing: `a`
  still refers to it". Nothing has to be freed and nothing can be used too late.
- An arena holds values that can be copied (numbers, and types made of them), since
  nothing in it is released one by one. One task has all of an arena.
- A `Pool<T>` keeps values of one type side by side. `insert(value)` gives a
  `Handle<T>`, `pool[handle]` is the value, `remove(handle)` takes it out as a `T?`,
  and `contains(handle)` says whether it is still there. `handles()` lists the handles
  of all values, `clear()` takes all out, and `len` and `is_empty` are those of every
  container.
- A handle is two numbers. It can be copied and kept anywhere, also inside the values
  of the pool, because it owns nothing and borrows nothing. The place of a value that
  was taken out is used again, and a handle to the old value still finds it gone.
  `pool[handle]` of a value that is gone stops the program; `Handle<T>::nothing()` is
  a handle that names no value.
- This is how values refer to each other without owning each other, where a `Weak`
  would need each value to be a `Shared` of its own.
- There is no allocator behind `List`, `Map` or `String` to choose yet: they take
  their memory from the system.

## Vectors

```
import std::simd;

Vector<float32, 4> a = [1.0, 2.0, 3.0, 4.0] as Vector<float32, 4>;
Vector<float32, 4> b = a * a + a;        // every lane at once
b[0] = 0.5;                              // one lane
float32[4] back = b as float32[4];
```

A `Vector<T, lanes>` (`std::simd`) is a fixed number of values of one type, its lanes,
that the processor works on all at once. The compiler keeps it in the vector registers
(SSE and AVX on x64, NEON on arm64).

- The lanes are whole numbers, `float32`, `float64` or `bool`. There are 1, 2, 4, 8, 16,
  32 or 64 of them, written as a number or a constant: `Vector<float32, width>`. Any of
  these works on every processor; where the processor has no instruction that wide,
  the work is split into smaller steps.
- A vector is made from an array of the same length with `as`, and turned back into
  one the same way: `[1, 2, 3, 4] as Vector<int32, 4>`, `v as int32[4]`. The values
  of the array must fit the lanes without `as`.
- `v[i]` reads or sets one lane. The index is checked: a constant while compiling, any
  other while the program runs, which stops it with exit code 101 when out of range.
  A range does not take a part of a vector: turn it into an array first.
- `+`, `-`, `*`, `/` and `%` work lane by lane on two vectors of the same type with
  number lanes, and so does `-` in front of one. Whole-number lanes follow the rules
  of single numbers: a lane that does not fit its type, a division by zero and the
  smallest number divided by -1 stop the program, and `--release` leaves these checks
  out.
- `&`, `|`, `^`, `<<`, `>>` and `~` work lane by lane on whole-number lanes. On `bool`
  lanes, `&`, `|`, `^` and `!` combine masks lane by lane.
- `as` from one vector to another with the same number of lanes converts every lane
  as `as` converts one value: `ints as Vector<float32, 4>`.
- `==` and `!=` compare whole vectors: `a == b` is true when every lane is equal. `<`,
  `>`, `<=` and `>=` do not compare vectors.
- A vector can be copied, has no owner to release, and can be a field, a list
  element or a generic argument. Generic code takes it as
  `Vector<T, lanes>` with `<T: Add, const int lanes>`; arithmetic on lanes of a
  generic type needs the same bounds as on single values.
- Its size is that of its lanes: a `Vector<float32, 4>` takes 16 bytes, and a `bool`
  lane takes one byte. It may be at any address in memory.

`std::simd` also has the pieces that loops over many numbers are made of, and helpers
that work on whole slices with them:

```
float32 total = sum((ref speeds).as_slice());
mul_add_into((borrow xs).as_mut_slice(), (ref vxs).as_slice(), copy dt);   // xs[i] += vxs[i] * dt
Vector<float32, 8> eight = load::<float32, 8>(ref (ref xs).as_slice(), 16);
```

- `load::<T, lanes>(ref items, at)` gives the `lanes` elements from `at` on as one
  vector, and `store(borrow items, at, v)` puts them back. Both check once that all
  the lanes are in the slice, and stop the program if not.
- `splat::<T, lanes>(x)` has `x` in every lane. `less_lanes`, `greater_lanes` and
  `equal_lanes` compare two vectors lane by lane and give a `Vector<bool, lanes>`;
  `select(mask, yes, no)` takes each lane from `yes` where the mask is true, else from
  `no`. `lane_min` and `lane_max` are the smaller and larger lane of two vectors;
  `any_lane` and `all_lanes` look at a mask.
- `lane_sum`, `lane_smallest` and `lane_largest` bring the lanes of one vector to one
  number.
- On whole slices: `sum`, `dot`, `min_of` and `max_of` (`none` for an empty slice);
  `fill`, `scale` and `clamp_all` change every element; `add_into`, `sub_into`,
  `mul_into` and `mul_add_into` change the elements of one slice by those of another
  of the same length, and stop the program if the lengths differ.
- The helpers take `slice_lanes` (8) elements at a time and the few left over one by
  one, so a slice of any length works. Their arithmetic is the same as a loop over the
  elements, except that `sum` and `dot` add the lanes in another order: with `float`
  elements, the last bits of the result can differ from adding one after another.
  That order is also what makes them faster than a plain loop, which the compiler may
  not reorder.

## Numbers and space

```
import std::math;
import std::simd;
import std::linear;

float32 side = sqrt(x * x + y * y);            // worked out in float32
float angle = atan2(1.0, 1.0);                 // and this in float

T area<T: Real>(copy T radius) {               // for both
    return T::from_float(pi) * radius * radius;
}

Vector<float32, 4> ahead = vector3::<float32>(0.0, 0.0, -1.0);
Matrix<float32, 4> place = translation(vector3::<float32>(10.0, 0.0, 0.0)) * rotation_y(0.5);
Vector<float32, 4> moved = (ref place).transform(point3::<float32>(1.0, 2.0, 3.0));
Quaternion<float32> turn = Quaternion<float32>::from_axis_angle(copy ahead, 0.25);
```

Numbers (`std::math`):

- A function of `std::math` works for every type it makes sense for, without a cast:
  `sqrt(x)` is worked out in `float32` for a `float32` and in `float` for a `float`.
  A decimal number written out is a `float` unless something says otherwise.
- Three interfaces say what a number type has, and generic code asks for them.
  `Number` is every number type: `T::zero()`, `T::one()`, `T::largest()`,
  `T::smallest()`, `T::from_int(n)`, `T::from_float(x)` and `to_float()`. `Signed` is
  the ones with negative values. `Real` is `float32` and `float`, with
  `T::epsilon()` and what the functions below need.
- `T::function()` calls a function of an interface that takes no `self`, on a type
  or on a generic parameter: `int8::largest()`, `T::zero()`.
- `min`, `max` and `clamp` work on everything that has an order. `abs` and `sign`
  work on every signed number, `pow_whole(base, n)` on every number with a whole
  exponent that is not negative.
- For an `int`: `gcd`, `lcm`, `modulo` (never negative, where `%` keeps the sign of
  the left side), `is_power_of_two`, `next_power_of_two`, and `saturating_add`,
  `saturating_sub` and `saturating_mul`, which stay at the largest or smallest `int`
  instead of stopping the program.
- For a `Real`: `sqrt`, `pow`, `hypot`, `exp`, `log`, `log2`, `log10`; `floor`, `ceil`,
  `round` (halves go away from zero), `trunc`, `fract`; `sin`, `cos`, `tan`, `asin`,
  `acos`, `atan`, `atan2(up, along)`, with angles in radians; `to_radians`,
  `to_degrees`; `lerp(from, to, t)` and `smoothstep(low, high, value)`; `is_nan`,
  `is_finite`.
- `pi`, `tau` and `euler` are `float` constants. A `float32` takes one with `as`,
  generic code with `T::from_float(pi)`.

Space (`std::linear`):

- The vector is the `Vector<T, lanes>` of `std::simd`. `std::linear` gives it methods
  for `T: Real`: `dot`, `length`, `length_squared`, `normalize`, `distance`,
  `lerp`, `reflect`, `angle_to` and `cross`. `normalize` of a vector of length 0
  gives a vector of zeros.
- A vector has 1, 2, 4, 8, ... lanes. A place or direction in space is one of four
  lanes: `vector3(x, y, z)` has 0 in the last, as a direction has, and
  `point3(x, y, z)` has 1 there, so that a matrix that moves things moves it.
  `vector2` and `vector4` make the others. `cross` uses the first three lanes.
- A `Matrix<T, size>` is `size` rows by `size` columns, for the vectors of `size`
  lanes: 2 or 4. `Matrix<float32, 4>::identity()` changes nothing;
  `transform(vector)` changes a vector; `a * b` does `b` first and then `a`.
  `transpose`, `determinant` and `inverse` are there for every size; `inverse` gives
  `none` for a matrix that flattens everything. `get(row, column)` and `set` reach
  one number, and `columns[c][r]` is the same number.
- The changes of space are matrices of 4: `translation(by)`, `scaling(factors)`,
  `rotation(axis, angle)`, `rotation_x`, `rotation_y`, `rotation_z`,
  `look_at(eye, target, up)`, `perspective(fov_y, aspect, near, far)` and
  `orthographic(left, right, bottom, top, near, far)`.
- The axes are right-handed: with x to the right and y up, z points at the viewer,
  and a positive angle turns counter-clockwise seen from where the axis points.
  A view looks along its own -z. `perspective` and `orthographic` put what is seen
  into the cube from -1 to 1 on every axis, depth too, as OpenGL and raylib want it.
- A `Quaternion<T>` is a turn in space as four numbers, `x`, `y`, `z` and `w`.
  `identity()`, `from_axis_angle(axis, angle)` and `from_euler(x, y, z)` (about the
  x axis first, then y, then z) make one. `a * b` does `b` first. `rotate(vector)`
  turns a vector, `to_matrix()` gives the same turn as a matrix, `to_euler()` the
  three angles. `conjugate`, `inverse`, `normalize`, `length`, `dot`. `slerp(to, t)`
  goes from one turn to another at an even speed, `nlerp` straight through and a
  little quicker.

## Random numbers

```
import std::random;

mut Random random = new Random(42);              // the same numbers in every run
int die = (borrow random).next_int(1, 7);        // 1 to 6
float part = (borrow random).next_float();       // from 0 up to 1
if (borrow random).chance(0.25) { ... }          // one time in four
shuffle(borrow random, (borrow cards).as_mut_slice());
int card = pick(borrow random, (ref cards).as_slice());

mut Random other = Random::from_system()?;       // other numbers in every run
```

A `Random` (`std::random`) is a generator of random numbers with a seed.

- The same seed gives the same numbers on every system and in every build. A game
  can replay a run, and a test can name the seed that broke it.
- `new Random(seed)` takes any `uint64`. `Random::from_system()` takes the seed from
  the system (`system_seed()`), and fails with `Error::Unsupported` where the system
  gives none.
- `next()` gives 64 random bits. `next_int(low, high)` gives a whole number from `low`
  up to, but not including, `high`, like the range `low..high`; `next_index(count)`
  one from 0 up to `count`. Each number is as likely as the others. An empty range
  stops the program.
- `next_float()` gives a `float` from 0 up to, but not including, 1, and
  `next_float32()` a `float32`. `next_float_in(low, high)` and
  `next_float32_in(low, high)` give one between two numbers.
- `next_bool()` is true half of the time, `chance(probability)` as often as asked.
- `next_normal(mean, deviation)` gives a number of the bell curve. It uses the
  logarithm of the C library, so its last bits can differ between systems. Everything
  else is the same everywhere.
- `pick(borrow random, ref items)` gives one element of a slice, and
  `shuffle(borrow random, borrow items)` puts a slice in a random order. `fill(borrow
  bytes)` fills a slice with random bytes.
- `split()` gives a second generator whose numbers have nothing to do with those of
  the first: one for each task, or for each part of a game. The same seed and the
  same splits give the same generators.
- A `Random` is plain data. It can be copied, stored in a type and sent to a task. A
  copy gives the same numbers as the one it was copied from.
- There is no generator that is simply there. A `mut` module-level variable exists
  once for every task and starts with its declared value, so every task would get
  the same numbers; and a hidden seed from the system would make no run like another.
  A program makes its generator and passes it on.
- The generator is xoshiro256\*\* by Blackman and Vigna, seeded through splitmix64.
  It is fast and good for games, simulations and tests. It is not for secrets: who
  sees a few numbers can work out the rest.

## Time

```
import std::time;

Instant start = Instant::now();
work();
Duration taken = (ref start).elapsed();
println(ref format "that took {taken}");          // that took 0.0152s

mut Stopwatch frames = Stopwatch::start();
while running {
    float dt = (ref (borrow frames).lap()).as_seconds();
    update(copy dt);
    pause_for(Duration::milliseconds(2))?;
}

DateTime now = DateTime::now_utc();
println(ref format "{now}");                      // 2026-12-10T17:53:08.25Z
```

There are two clocks. The time of day says when something is, and jumps when the
clock of the machine is set. The clock that only goes forward says how long something
took.

- A `Duration` is a length of time, counted in nanoseconds. It is made with
  `Duration::seconds(n)`, `milliseconds`, `microseconds`, `nanoseconds`, or
  `seconds_float(0.25)`. `+`, `-`, `<` and `==` work on it, and it can be negative.
  `as_seconds()` gives a `float`; `whole_seconds()`, `whole_milliseconds()`,
  `whole_microseconds()` and `whole_nanoseconds()` give whole numbers. `times(n)` and
  `scaled(factor)` make it longer or shorter. It is written in seconds: `1.5s`.
- An `Instant` is a moment on the clock that only goes forward. `Instant::now()` reads
  it, `elapsed()` says how long ago that was, `since(ref earlier)` what two are apart,
  and `after(time)` gives a later one. Instants are compared with `<`. A later one is
  never before an earlier one.
- A `Stopwatch` measures from `Stopwatch::start()`. `elapsed()` is the time since
  then. `lap()` is the time since the last lap, which is the time of a frame when it
  is called once a frame. `restart()` begins anew.
- `pause_for(time)` waits for a `Duration`, never shorter and as exactly as the
  system allows. The last part of the wait is spent looking at the clock: 16
  milliseconds on Windows, 2 elsewhere. `pause(milliseconds)` is the plain wait. Both
  come back with `Error::Cancelled` when the task is asked to stop.
- `now_ms()` and `now_ns()` are the time of day, counted from the start of 1970.
  `steady_us()` is the clock that only goes forward, in microseconds. `cpu_ms()` is the
  processor time the program has used.
- A `DateTime` is a moment as a date and a time of day: `year`, `month` (1 to 12),
  `day`, `hour`, `minute`, `second`, `nanosecond`, and `offset`, the seconds its clock
  is ahead of UTC. The fields can be read and set; `is_valid()` says whether they name
  a moment that exists.
- `DateTime::from_unix(seconds)` makes one in UTC from the seconds since 1970, and
  `to_unix()` gives the seconds back. Both work before 1970 too. They are written in
  hkl, with whole numbers, and are the same on every system.
- `DateTime::now_utc()` is now. `DateTime::now_local()` is now on the clock where the
  machine stands; `local_offset(seconds)` asks the system how far that clock is ahead
  of UTC at a moment, summer time included. `at_offset(seconds)` writes the same
  moment for another clock.
- `weekday()` gives a `Weekday` (`Weekday::Monday` to `Weekday::Sunday`), and
  `day_of_year()` the day in its year. `after(time)` and `since(ref earlier)` work as
  for an `Instant`.
- A `DateTime` is written the way ISO 8601 says: `2038-01-19T03:14:08Z`, or
  `2024-06-01T14:30:00+02:00` for a clock ahead of UTC.
- `days_from_date(year, month, day)` and `date_from_days(days)` count days from the
  1st of January 1970. `is_leap_year(year)` and `days_in_month(year, month)` say what
  a year and a month hold. The calendar is the one in use today, also for years
  before it was made. There are no leap seconds.

## Files

```
import std::fs;

String text = read_file("notes.txt")?;
write_file_bytes("save.bin", (ref bytes).as_slice())?;

mut File file = File::edit("save.bin")?;
(borrow file).seek(16, SeekFrom::Start)?;
int got = (borrow file).read(borrow header)?;
(borrow file).close()?;

for (String line in FileReader::open("notes.txt")?) {
    println(ref line);
}

create_dir_all("saves/slot1")?;
String path = path_join("saves/slot1", "world.dat");
```

`std::fs` reads and writes files, as a whole or in pieces, works with directories, and
takes paths apart.

- Every call that can fail gives a `T!` with a built-in `Error`: `NotFound` when there
  is nothing at the path, `PermissionDenied`, `AlreadyExists`, `InvalidArgument` for a
  name the system does not take, and `Io` for everything else. The older `remove_file`,
  `set_current_dir`, `file_exists` and `is_dir` say `true` or `false`.
- Bytes are never changed on the way. Every file is opened the binary way, on Windows
  too, so what is written is what is read back.
- A path is a text, a `str` or a `String`. There is no type of its own for it: a path
  goes to and comes from everything else in the library as it is.

Whole files:

- `read_file(path)` gives the content as a `String`, `read_file_bytes(path)` as a
  `List<uint8>`.
- `write_file(path, text)` and `write_file_bytes(path, bytes)` make the file or
  replace what was in it. `append_file` and `append_file_bytes` add to its end, and
  make the file if it is missing.
- `copy_file(from, to)` copies the content. `rename(from, to)` gives a file or a
  directory another name, or moves it; a file that has the new name is replaced.

A file that is open:

- A `File` is read and written at one place, which moves on with every byte.
  `File::open(path)` reads a file that is there. `File::create(path)` makes a file, or
  empties the one that is there, and can write and read it. `File::append(path)`
  writes at the end. `File::edit(path)` reads and writes a file that is there and keeps
  its content; `File::edit_or_create(path)` makes it if it is missing.
- `read(borrow bytes)` fills a slice and says how many bytes it read: fewer only at the
  end of the file, 0 when nothing is left. `read_exact` fails with `InvalidData` if the
  file ends first. `read_all()` gives the rest of the file.
- `write(ref bytes)` and `write_text(ref text)` write everything they are given.
- `seek(offset, from)` moves the place and gives the new one, counted from the start.
  `from` is `SeekFrom::Start`, `SeekFrom::Current` or `SeekFrom::End`. `position()` is
  the place, `size()` the length of the file.
- `flush()` hands what was written on to the system.
- The file is closed when the value dies. `close()` closes it earlier and says whether
  everything arrived. A closed file fails with `InvalidArgument`.
- A `File` can be handed to another task.

Lines and many small writes:

- A `FileReader` reads a file in large pieces. `read_line()` gives the next line as a
  `String?`, and a `for` loop walks all lines. A line ends with `\n` or `\r\n`; the end
  is not part of the line. The last line needs no end, and a file that ends with an
  end of line has no empty line after it. `none` also ends the lines when reading
  fails; `failed()` tells the two apart.
- A `FileWriter` collects what is written and hands it on in large pieces.
  `write_line(text)` writes the text and `\n`, on every system. What is still
  collected is written when the writer dies; `close()` does it earlier and says
  whether it worked.

What a path is:

- `file_info(path)` gives a `FileInfo`: its `kind` (`FileKind::File`, `Directory`,
  `Link` or `Other`), its `size` in bytes, and `changed`, the time of the last change in
  seconds since the start of 1970. A link is followed.
- `exists(path)` says whether there is anything, `is_file` whether it is a file,
  `is_dir` whether it is a directory.

Directories:

- `create_dir(path)` makes one directory; `create_dir_all(path)` also makes the ones
  on the way, and is fine with what is there already.
- `remove_dir(path)` removes an empty directory, `remove_dir_all(path)` one with
  everything in it. A link in it is removed, not what it leads to.
- `list_dir(path)` gives the names in a directory, `list_entries(path)` the names with
  what each is, as `DirectoryEntry` values. Both are sorted by name, byte by byte, so
  the order is the same on every system.
- `walk_dir(path)` gives everything below a directory. Each name is the path from the
  directory on, with `/` between its parts. A directory comes right before what is in
  it. Links are listed and not followed.
- `current_dir()` and `set_current_dir(path)` are the directory that names without one
  are looked up in. `temp_dir()` is the directory of the system for files that are not
  kept.

Paths as text. These only look at the text, never at the disk:

- The separator is `/`. On Windows `\` is one as well, and a path can start with a
  drive (`C:\`). On the other systems `\` is a letter like any other.
- `path_join(a, b)` puts `b` inside `a`, with a `/` where one is needed. If `b` is
  absolute the result is `b`.
- `path_name` is the last name, `path_parent` the path without it. `path_stem` is the
  last name without its extension and `path_extension` the extension without the dot:
  `notes` and `txt` for `a/notes.txt`. A dot at the very start of a name, as in
  `.config`, starts no extension. These four give views of the path.
- `path_with_extension(path, "md")` changes the extension; an empty one takes it away.
- `path_is_absolute(path)` says whether a path starts at a root.
- `path_normalize(path)` leaves out `.`, takes `name/..` away, and writes one `/`
  between the names. `path_parts(path)` gives the root, if there is one, and the names.

## The network

```
import std::net;

Listener listener = new Listener(8080)?;                      // every address of this machine
for (Connection connection in borrow listener) {
    invoke handle(move connection) in connections;            // a task for each
}

Connection connection = new Connection(ref Address::loopback(8080))?;
(ref connection).write_text("hello")?;
(ref connection).end_writing()?;
String answer = (ref connection).read_text()?;

Datagram socket = new Datagram(ref Address::any(0))?;
(ref socket).send_to((ref bytes).as_slice(), ref Address::parse("10.0.0.7:9000")?)?;
```

`std::net` has connections (TCP) and datagrams (UDP), for IPv4 and IPv6.

- An `IpAddress` is a machine: `IpAddress::parse("10.0.0.1")`, `IpAddress::v4(10, 0, 0, 1)`,
  `IpAddress::v6(bytes)`, `loopback()`, `any()`, `broadcast()`, and `loopback6()` and
  `any6()` for IPv6. An `Address` is a machine and a port: `new Address(ip, 8080)`,
  `Address::loopback(8080)`, `Address::any(8080)`, `Address::parse("[::1]:8080")`. Both
  can be written into a `format` text and compared with `==`. `parse` gives `none` for
  a text that is not an address. An IPv6 address is written the short way, with `::`
  for the longest run of zeros.
- `lookup("example.org", 80)` asks the system for the addresses of a name and gives a
  list of them, each with the port. It fails with `Error::NotFound`.
- A `Listener` waits at a port for programs that connect. `new Listener(port)` listens
  on every IPv4 address of the machine, `Listener::bound_to(ref address)` at one
  address. Port 0 asks the system for a free one; `port()` says which. `accept()` gives
  the next `Connection`, and a `for` loop takes them one after the other.
- A `Connection` is a stream of bytes in both directions. `new Connection(ref address)`
  connects, `Connection::within(ref address, milliseconds)` gives up after a while,
  `Connection::to_host("example.org", 80)` and `to_host_within` take a name and try its
  addresses in turn.
- `read(borrow bytes)` gives how many bytes came, at least one, and 0 when the other
  side has ended its writing. `read_exact` fills a slice, `read_all` adds everything
  up to the end to a list, `read_text` gives it as a `String`. `write(ref bytes)` says
  how many bytes were taken; `write_all` and `write_text` write everything.
  `end_writing()` says that this side writes no more; the other side can still answer.
- `local()` and `peer()` are the addresses of the two ends. `set_no_delay(true)` sends
  small writes at once.
- Reading and writing take the connection by `ref`, so one task can read while another
  writes. The settings take it by `borrow`.
- A `Datagram` sends and receives single packets. `new Datagram(ref address)` takes a
  port (0 for any). `send_to(ref bytes, ref address)` sends one, `receive_from(borrow
  bytes)` waits for one and gives a `Packet`: its `count` of bytes and its `sender`.
  What does not fit into the slice is lost. After `connect(ref peer)`, `send` and
  `receive` talk to that peer only. `set_broadcast(true)` allows sending to
  `IpAddress::broadcast()`.
- A call that waits can be given a time limit: `set_read_limit(milliseconds)` and
  `set_write_limit(milliseconds)` on a `Connection` and a `Datagram`. When the time is
  over the call fails with `Error::TimedOut`. 0, the start, is no limit.
- A task that waits in one of these calls and is asked to stop (`cancel`, or the time
  limit of its group) comes back with `Error::Cancelled`. It finds out within 20
  milliseconds: a waiting task looks up that often, as one that waits at a channel
  does. `lookup` is the one call that cannot be stopped this way.
- Every call that can fail gives a `T!` with a built-in `Error`: `ConnectionRefused`
  (nothing listens there), `ConnectionLost` (the other side is gone), `TimedOut`,
  `Cancelled`, `AddressInUse`, `NotFound` (a name without an address),
  `PermissionDenied`, `InvalidArgument`, `Unsupported`, and `Io` for the rest.
- A `Listener`, a `Connection` and a `Datagram` are closed when they die. They can be
  moved into a task and shared between tasks by `ref`.
- A program that imports `std::net` is linked with the socket library on Windows
  (`ws2_32`); on the other systems sockets are part of the C library.
- Not there yet: TLS, waiting on several sockets at once in one task, and a second
  handle to one connection.

## Namespaces

```
namespace geo {
    public type Point { public int x; public int y; }
    public int area(copy int w, copy int h) { return w * h; }

    namespace inner {
        public int twice(copy int n) { return n * 2; }
    }
}

geo::Point p = new geo::Point(1, 2);
int a = geo::area(3, 4) + geo::inner::twice(5);
```

- Every file is a namespace. It is named by the last part of its module path, `shapes`
  for `import geometry::shapes;`, or by what `as` says.
- `namespace name { ... }` declares a namespace in a file or in another namespace. It
  may hold everything a file may hold, except imports. `namespace` is a reserved word.
- Outside a namespace, its members are written with its name in front: `geo::area`,
  `geo::inner::twice`. Inside it, its own names, those of the namespaces around it and
  those of the file are written plainly, the innermost first.
- A name written plainly is looked for in this order: the local variables; the
  namespace the code is in, then each one around it, out to the file; the names that
  imports bring in; what is there without an import (`std/builtin.hkl`).
- Two imports that bring in different declarations of one name are an error only where
  the name is used plainly: "`trim` is in both `text` and `mine`: write `text::trim` or
  `mine::trim`". Two imports that give the same name to their modules are an error only
  where that name is put in front of another.
- A name with namespaces in front works wherever a name can stand: in calls, as a
  function value, for constants and module-level variables, in types (`geo::Point`,
  `geo::Box<int>`), after `new`, for variants and in patterns (`geo::Shape::Circle r`,
  `geo::limit => ...`), for interfaces in bounds and after `with`, for the length of an
  array (`int[geo::size]`), and for routines after `invoke`. `a::b` is always such a
  name, also where a variable is called `a`.
- `private` and `public` work on a namespace and on its members as on any declaration,
  with the same meaning. Another file sees a member only if it and every namespace
  around it may be used there: `public`, or without a word in a file of the same
  package. `private` is per file, not per namespace: within its file, everything is
  reachable.
- An import brings in the namespaces of the module that the file may use as names:
  `shapes::area`, or with the module in front, `geo::shapes::area`. The members of a
  namespace are never brought in without its name.
- A namespace name is declared once in a scope.
- Names in different namespaces never clash, in the whole program.
- Messages write a name the way the code at that place writes it. Where two different
  things would look the same, both are shown with their namespaces: "expected
  `geo::Point`, found `Point`".

## Concurrency

Status: being implemented, in both compilers. Done: `routine`, `invoke`, `group` and
`wait` on threads of the operating system, results that go to places and to handles,
the stack size, the borrow rules for tasks, handles that cannot leave their
function, `mut` module-level variables per task with the warning that follows calls,
the cell type, the checks for what can be sent and shared (`Send`, `Share`),
`cancel`, `return?`, time limits, `std::sync` (`Atomic`, `Lock`, `Channel`,
`Shared`), live values with `update()`, routines as function values, also with
live values (`routine<float> function<...>`), and loops that run at once
(`invoke for`, only in the compiler written in hkl). Not done yet: many tasks that
share a few threads. On systems other than Windows, threads and locks go through
`pthread` and the number of processors through `sysconf`: the tests pass on Linux
(x64, and arm64 under emulation); on macOS this has not been run yet.

How the implementation differs from the text below so far:

- An `invoke` gives a handle wherever it is not assigned to a place of the result's
  type, not used as a statement, and not behind `wait`.
- For a generic type, the bounds of `extend ... with Send { }` and
  `extend ... with Share { }` say when it can be sent or shared:
  `extend<T: Send> Lock<T> with Share { }`.
- `cancel tasks;` is a call of `hkl_cancel(ref tasks)` in the built-in file, so
  `cancel 5;` gets the message of any argument of a wrong type. A task finds out that
  it was asked to stop in `pause` (`std::time`) and in `send` and `receive` of a
  channel, which then fail with `Error::Cancelled`.
- The starting value of a live value is a number, a name, a call or something in
  parentheses: `>` ends the list. It is worked out where the `invoke` is written and
  again where the routine starts, so it should not depend on anything but constants.
- Two tasks cannot show their live value in the same `live<T>`; in a loop, an
  element of an array whose index is the loop variable is a place of its own, as for
  results.
- A `live<T>` that no `invoke` has named yet stops the program when it is read.
- A routine is checked together with every function it calls: none of them may use
  a module-level variable that cannot be shared, and for each `mut` one that they use
  there is a warning at the routine that names the call it goes through. Calls
  through function values and through values of an interface are not followed. The
  module-level variables of the built-in file are left out of both.
- A group is never moved or handed back, as the text below says; the compiler
  rejects it.
- An element of an array is a place of its own for a result or a live value only if
  its index is the variable of the loop right around the `invoke`.
- No function, method or closure hands back a type that holds a handle: not a
  `Task<int>`, a `List<Task<int>>`, a `Task<int>?`, nor a type with a field that
  holds one. A reference to a handle (`ref Task<int>`) is not handed back either.
- After `wait tasks;` a group that was cancelled, or had a time limit, is as good as
  new.
- A task that computes for long asks `cancelled()` (`std::sync`) now and then.
- A `Channel` stands in for the end that was not handed out yet, and for nothing
  else: a `for` loop over a receiver ends when the last `Sender` is gone, also while
  the `Channel` is still there.
- What `update()` gives refers to its `live<T>` and cannot outlive it.
- A stack size is how far the stack of the task can grow.
- `(ref place) as ptr<T>` is the address of a place. `Cell<T>` and the `atomic_...`
  functions are in the built-in file. An `if` whose condition is `on_windows()` or
  `on_macos()` generates only the side that holds.
- A routine as a value fits the type without its live values, or none of them: a
  `routine<float, int> function<...>` does not fit a `routine<float> function<...>`.
  Through a value, the starting values are worked out where the `invoke` is written
  by code that the value brings along.
- `routine<none> function<...>` is not a type: without live values it is
  `routine function<...>`. At the top level, `routine<none>` and a `<` `>` with a
  starting value in it begin a routine that is declared.
- In the body of an `invoke for`, the place whose elements are changed is a
  variable from around the loop, or a field of one (`self.pixels[i]`), indexed right
  there with the loop variable. `grid[i][j]` in an inner `invoke for` over `j` is
  not such a place: borrow the row first (`borrow int[5] row = borrow grid[i];`).
- A part of an `invoke for` always runs on a thread other than the one of the loop,
  also when there is only one part. The number of threads is worked out the first
  time an `invoke for` runs, and kept from then on.
- The threads that run the parts are started the first time an `invoke for` needs
  them, and wait for the next loop after that: one thread for each part, every time,
  would cost more than many loops take. A thread that is done looks for the next loop
  for some tens of microseconds before it sleeps, and so does the loop while its parts
  run. One loop uses these threads at a time; a loop that starts while another uses
  them, in a part of it or in another task, starts threads of its own.
- The `mut` module-level variables that the body of an `invoke for` uses are warned
  about where the body uses them. Calls are not followed, as they are for a routine.

A program does several things at once by starting routines as tasks. There is no
`async` and no `await`: a task has a stack of its own, so a function is the same
function whether a task runs it or not, and any function can be called from a task. In
the first version every task is a thread of the operating system.

The words `routine`, `invoke`, `group`, `live`, `wait` and `cancel` become keywords.

`group`, `live<T>` and `routine function<...>` are types of the built-in file
underneath (`Group`, `Live<T>` and `RoutineFunction<F, L>`, where `L` is the tuple of
the types of the live values), but the compiler writes them in its messages the way a
program does: `group`, `live<float>`, `live<float, int>`, `routine function<int(char)>`,
`routine<float, int> function<int(char)>`.

### Routines

```
routine int checksum(ref str text) { ... }

int sum = checksum("abc");               // an ordinary call, it runs right here
```

- `routine` in front of a function says that it may be started as a task. It stays an
  ordinary function: it can be called from anywhere, and it can call anything.
- The compiler checks a routine where it is declared:
  - a `copy`, `deep` or `move` parameter, and the result, need a type that can be sent
    to another task;
  - a `ref` parameter needs a type that can be shared between tasks;
  - a `borrow` parameter is allowed as it is: the borrow checker keeps everything else
    away from the value while the task runs.

  For a generic `T` this is checked where the routine is used.
- Whether a type can be sent, and whether it can be shared, follows from its fields.
  There is no annotation, as with copying. A `ptr<T>` can be neither; a type that is
  built on `unsafe` says so itself, with the interfaces `Send` (can be sent) and
  `Share` (can be shared): `extend T with Send { }`.
- A method can be a routine; `self` counts as a parameter.
- Only a named function can be a routine. There is no routine closure.

### Starting a task and waiting for it

```
group tasks;
mut int[25] results = [0; 25];
for (uint8 i in 0..25) {
    results[i] = invoke checksum(ref texts[i]) in tasks;
}
wait tasks;                               // from here on `results` can be read

int now = wait invoke checksum("abc");    // start one task and wait for it right away
```

- `invoke f(arguments)` starts the routine `f` as a task. The arguments are passed as
  in a call. Calling `f` without `invoke` runs it right there, as always.
- A `group` holds tasks. `invoke ... in tasks` puts the new task into the group
  `tasks`. An `invoke` without `in` belongs to the function it is written in.
- `wait tasks;` waits until every task of the group is done. A group that is not
  waited for is waited for where it dies, and the tasks of a function before the
  function returns. No task is still running when what started it is gone.
- Waiting is always written. `int n = invoke f();` does not wait; `wait invoke f()`
  does, and gives the result.
- The result of a task goes to the place the `invoke` is assigned to. The place is
  written when the task is done, and cannot be used before the wait. In a loop, an
  element of an array can be that place if its index is the loop variable, so that
  no two tasks write the same element.
- Where the number of tasks is not known beforehand, the `invoke` gives a handle, a
  `Task<T>`, that can be stored, in a list for example; `wait` on the handle gives the
  result: `Task<int> t = invoke work() in tasks;` and `int n = wait t;`. A handle
  cannot leave the function it was made in: no function, method or closure hands
  one back.
- What is passed with `ref` or `borrow` stays borrowed until the wait. So
  `invoke add(borrow total)` twice is an error, and a variable that only lives for one
  round of a loop cannot be passed by reference.
- The result of a routine that can fail (`T!`, `T!E`) must be taken. An `invoke` of
  one that drops the result is an error.
- `return? value;` and `return?;` leave a function early: its own tasks are asked to
  stop and then waited for. A `?` that fails does the same. A plain `return` only
  waits for them. Otherwise `return?` is the same as `return`; in a closure it
  concerns the closure's own tasks, and in a function without tasks of its own it is
  a plain `return`.
- `panic` stops the whole program, in a task as anywhere else.

### Stack size

```
routine int small(copy int n) { ... }                          // the usual size
routine<none><256> int parse(ref str text) { ... }             // 256 kB, no live values

const int parser_stack = 512;
routine<float progress = 0.0><parser_stack> int deep(ref str text) { ... }
```

- A task gets a stack of a usual size when nothing is written.
- A second pair of `<` `>` gives the size in kilobytes. It is a whole number that is
  known when the program is compiled: a literal or a constant.
- The first pair holds the live values, described below. `none` there says that the
  routine has none.

### Live values

A routine can show values to the rest of the program while it is still running.

```
routine<float progress = 0.0> int method(copy char param) {
    ...
    progress = 0.5;
    ...
}

live<float>[25] progress;
group tasks;
for (uint8 i in 0..25) {
    results[i] = invoke<progress[i]> method(('a' as uint8 + i) as char) in tasks;
}
while progress[12] < 1.0 {
    show(progress[12]);
}
wait tasks;
```

- `routine<Type name = value>` declares a live value. Inside the routine the name is a
  variable that can be assigned to. Nothing else can change it.
- The starting value is required. If it holds a comparison, it stands in parentheses,
  because `>` ends the list.
- The type must be one that can be copied.
- The caller keeps the value in a `live<T>` and names it at the `invoke`:
  `invoke<slot> f()`. A `live<T>` has no value before that; from the `invoke` on it
  has the starting value.
- Naming one is not required. In an `invoke` without it, and in an ordinary call, what
  the routine assigns is dropped.
- A `live<T>` is read like a `T`. Every read gives a copy of the value as it is at
  that moment. It can be passed by `ref` to other routines, which can read it too.
- It is the latest value, not a list of all of them: a reader that looks rarely misses
  what was written in between. A channel is for values that must all arrive.
- A live value is assigned as a whole: `status = new Status(10, 200, 1.5);`, not
  `status.done = 10;`. A reader never sees a part of one value next to a part of
  another.
- A routine can have several live values. Each is assigned on its own and kept in a
  `live` of its own:

  ```
  routine<float progress = 0.0, int stage = 0> void work() { progress = 0.5; stage = 3; }

  invoke<p, s> work() in tasks;
  ```

- Values that belong together are one live value, a tuple or a `type`. They are
  written and read together. `live<float, int>` is short for `live<(float, int)>`:

  ```
  routine<(float, int) state = (0.0, 0)> void work() { state = (0.5, 3); }

  live<float, int> slot;
  invoke<slot> work() in tasks;
  ```

- `update()` waits for the next change instead of looking again and again. The loop
  ends when the task is done:

  ```
  for (Status s in (ref status).update()) {
      println(ref format "{s.done} of {s.total}");
  }
  ```

### Routines as function values

```
routine function<int(copy char)> worker = method;
results[0] = invoke worker('a') in tasks;

routine<float> function<int(copy char)> tracked = method;
results[1] = invoke<progress[1]> tracked('b') in tasks;

function<int(copy char)> plain = worker;
```

- `routine function<...>` is the type of a routine as a value. Only such a value, or a
  routine named right there, can follow `invoke`.
- The types of the live values are part of the type: `routine<float> function<...>`,
  and for several in the routine's order `routine<float, int> function<...>`. An
  `invoke` through the value names them as for the routine itself.
  A routine that has live values also fits the type without them; what it assigns is
  then dropped.
- A routine fits a plain `function<...>` of the same parameters and result. A function
  that is not a routine does not fit a `routine function<...>`.
- The stack size is not part of the type. It travels with the value.

### Groups that live long

```
routine<none><1024> void serve(ref group g, move mut Listener listener) {
    for (Connection c in borrow listener) {
        invoke handle(move c) in g;
    }
}

int! main() {
    group threads;
    invoke serve(ref threads, new Listener(8080)?) in threads;
    // whatever main does itself
    wait threads;
    return 0;
}
```

- A group is declared where it should live: in `main` for the whole run of the
  program, or as a module-level variable. There are no tasks that belong to nothing.
- A group is never moved. It is passed by `ref`, also to routines, so a task can put
  more tasks into the group it is in.
- A group holds on to the tasks that still run. A task that is done is let go of
  when the next one is started in the group, so a group that gets a task for every
  connection of a server does not grow with the connections it has had.
  `examples/http_server.hkl` is such a server.
- An `invoke` into a group that came in by `ref` takes only what the task can keep:
  arguments passed with `move`, `copy` or `deep`, or a `ref` to a module-level value.
  The function cannot know how much longer than its own variables the group lives.

### Stopping tasks

- `cancel tasks;` asks every task of a group to stop. Nothing is stopped by force.
- A task that was asked to stop finds out where it waits in the standard library (for
  a channel, a lock, input, a pause): the call comes back with the error
  `Error::Cancelled`. It is passed on with `?` like every other error, and everything
  the task holds is released the usual way.
- No parameter carries this. Every task knows the group it is in.
- A group can have a time limit: `(ref tasks).limit(milliseconds)` asks its tasks to
  stop when that many milliseconds from now are over. Groups made by its tasks have
  it as well.

### Module-level variables

- A `mut` module-level variable exists once for every task. Each task starts with the
  declared value. A program without tasks works as before.
- The compiler warns where a routine, or something a routine calls, uses one: the
  change is not seen by the other tasks.
- A module-level variable without `mut` exists once and is read by all tasks. If its
  type cannot be shared, a routine cannot use it, nor can the body of an
  `invoke for`.
- State that tasks change together is a module-level variable without `mut` whose type
  is a lock or an atomic number.

### What tasks share

These are in the standard library, written in hkl.

- Nothing is changed through a `ref`, also not in `unsafe`, except inside one built-in
  cell type, `Cell<T>`. The compiler may rely on that. Everything below is built on
  the cell.
- A lock, `Lock<T>`, owns the value it guards. The value is reached only while the
  lock is held.
- Atomic numbers: `Atomic`.
- Channels with a fixed number of places: `Channel<T>`. A channel has a sending end,
  `Sender<T>`, and a receiving end, `Receiver<T>`, each a value that is owned. It is
  closed when the last sending end dies. Receiving gives a `T?`, so a `for` loop takes
  values until the channel is closed.
- A pointer that counts its owners across tasks: `Shared<T>`. Making one is written
  out, like `heap`. A `Weak<T>` looks at its value without owning it. Both are
  described under "Values with several owners".
- A loop that splits a range into parts and runs them at once, on a fixed number
  of threads: `invoke for`, below. One task per element would be too many.

### Loops that run at once

```
mut int[1000] squares = [0; 1000];
invoke for (int i in 0..1000) {
    squares[i] = i * i;
}
// all parts are done here
```

- `invoke for (Type name in low..high) { ... }` is a statement. The range is split
  into parts of nearly the same size, and the parts run at the same time. Each part
  runs the body for its numbers, in order. The statement ends when all parts are
  done.
- Only a range of whole numbers can be split this way, not a list or an array:
  loop over the numbers of its places instead. The loop variable has the declared
  type, and the bounds are converted as in a `for`. It cannot be `mut`.
- There is one part for every thread, and never more parts than numbers. The number
  of threads is fixed when the program starts: the number of processors of the
  machine, or the whole number in the environment variable `HKL_THREADS`. An empty
  range does nothing.
- A part is a task like any other, also on a thread that ran parts before. It has its
  own `mut` module-level variables, which start with the declared value; the compiler warns where the body uses one,
  because what the loop does to it is not seen after the loop. `cancelled()` works
  in a part: the parts are in a group that is in the group of the task that runs
  the loop, so what stops that task stops them. `panic` stops the whole program.

The parts run at the same time, so the body follows the rules of a routine that
several tasks run at once:

- It may read every variable from around the loop whose type can be shared between
  tasks, and pass it on by `ref`. Otherwise: "the parts of an `invoke for` run at
  the same time and share `cell`, but a `Cell<int>` cannot be shared between
  tasks".
- It may change an element of an array, a slice or a list from around the loop
  through the loop variable: `place[i] = value`, `place[i] += value`, a field of
  the element (`points[i].x = 1.0`), and `borrow place[i]`. Then every part touches
  only its own elements. The type of the elements must be one that can be sent to
  another task. `place` is a variable or a field of one (`self.pixels[i]`), and `i`
  is the loop variable of this `invoke for` itself.
- A place whose elements are changed is used in the loop only like that, at `[i]`:
  reading it as a whole could see what another part is changing.
- Nothing else from around the loop is changed or moved in it: "the parts of an
  `invoke for` run at the same time, so `total` cannot be changed in it: only an
  element at `[i]` can". Changing covers assigning, `borrow` (also a method that
  takes its receiver by `borrow`) and an element at another index; moving is "...
  so `name` cannot be moved in it".
- Variables declared in the body belong to the part. Ordinary loops, `continue`,
  `switch by` and `mode` blocks work in it as anywhere.
- The body cannot leave the loop or the function early, since the other parts would
  go on: no `break` (it is an error), no `return` or `return?`, and no `?` that
  would leave the function.
- A task started in the body goes into a group from around the loop:
  `invoke work(i) in tasks`. An `invoke` without a group would belong to the
  function, from several tasks at once. `wait invoke ...` is fine.

### Order of work

1. The rule about `ref` and the cell type.
2. Which types can be sent and shared; the rule for module-level variables.
3. `routine`, `invoke`, `group` and `wait` on threads of the operating system. The
   output buffer and the leak check of the runtime must work with several threads.
4. Live values.
5. Lock, atomic numbers, channels, the counting pointer.
6. `cancel` and time limits.
7. Loops that run at once (done: `invoke for`). Then: whether many tasks should
   share a few threads, for programs with very many connections.

## Unsafe and C interop

- `unsafe { }` blocks allow raw pointer use.
- `extern "C"` declares C functions. A program is linked with the C library, so its
  functions can be declared and called:

  ```
  extern "C" {
      ptr<uint8> malloc(copy uint64 size);
      int32 snprintf(copy ptr<uint8> buffer, copy uint64 size, copy ptr<uint8> pattern, ...);
      float c_sqrt(copy float value) as "sqrt";
      int write_bytes(copy int32 file, copy ptr<uint8> data, copy uint64 count) as "write" windows "_write";
  }
  ```

- `...` after the parameters says that the function takes more arguments, like
  `printf`. What is passed there is a number or a `ptr`; small numbers are widened the
  way C does it.
- `as "name"` gives the name the function has in C when it should have another one in
  hkl. A name for one system can follow: `windows`, `linux` or `macos`.
- A text written in the program is followed by a zero byte in memory, so
  `str_start("%d\n")` is also a text as C wants it. A `str` that was cut out of another
  one is not: `hkl_c_string(ref text)` makes a copy that is, to be given back with
  `hkl_c_string_free`.
- For code at this level the built-in declarations have: `str_start(ref text)` and
  `str_from(start, len)` to get at the bytes of a text and to make a text from bytes;
  `hkl_mem_alloc`, `hkl_mem_realloc` and `hkl_mem_free` for raw memory that the leak
  check counts (`hkl_mem_realloc` of a null pointer is new memory); `wrapping_add`, `wrapping_sub` and `wrapping_mul` on `uint64`, which
  wrap around instead of stopping the program; `on_windows()` and `on_macos()`; and `program_args()`.

## Provisional syntax chosen while writing the parser

These were not discussed; they are the parser's current behaviour and open to change.

- Literals (`1`, `"x"`, `true`) are patterns in `switch by` too, and so are constants.
- An arm body is a block, or an expression followed by `,`.
- `a..b` is a range.
- Explicit generic arguments on a lowercase function need `::<`: `max::<int>(a, b)`.
  After an uppercase name, `<` opens them directly: `new List<int>()`.
- `if`, `while`, `for`, `switch`, `unsafe` and `{ }` need no `;` when used as a statement.
- A generic extension declares its parameters after `extend`: `extend<T: Ordered> List<T> { ... }`.
- An interface lists required interfaces after `:`: `interface Ordered: Equal { ... }`.
- Module-level variables: `int limit = 10;`, `mut int counter = 0;`.
- All keywords are reserved, so `new`, `type`, `heap`, `stack`, `by`, `with`, `auto`, `in`,
  `public`, `private` and the mode words cannot be used as names. Construction is always `new T(...)`.
- Operators: `+ - * / %`, `== != < > <= >=`, `&& || !`, `& | ^ ~ << >>`, `as`,
  `= += -= *= /= %=`, unary `*` to read through a `ptr<T>`.
- Strings use `"..."` with `\n \t \r \0 \\ \" \' \xNN \u{...}` and cannot span lines.
  Characters use `'x'`.

## Provisional rules chosen while writing name resolution

- A mode is required on every variable or part of one that is handed to a call: `take(ref a)`,
  `take(ref c.n)`, `take(copy items[0])`, `Shape::Circle(move r)`, `(ref v).len()`.
  Reading a field or an element (`c.n`, `items[i]`) is not a call and needs none.
- Storing a variable needs a mode as well: `Memory b = move a;`, `b = copy a;`,
  `Memory { size = copy size; }`. Arithmetic such as `c += a` or `a + 1` only reads and needs none.
- `return a;` needs no mode. The function signature says how the result is handed back:
  `ref float32 f(...)`, `copy int get(ref self)`. Without a mode the result is moved out.
- `none` is the empty value of a `T?`.
- Implicit conversions: a `T` becomes a `T?` or `T!`, and a number widens to a larger type
  of the same kind (`int32` to `int64`). Everything else needs `as`.
- A parameter accepts only its own mode, except that a `move` parameter also accepts
  `copy` and `deep`, which hand over a copy and keep the caller's value.
- A name may not be declared twice in the same block; an inner block may reuse it.
- A pattern may leave out the names to ignore the payload: `Shape::Circle => ...`.
- A lifetime argument may be left out: `Parser` for `type Parser<a>`.
- An interface is not a type: `void f(ref Named n)` is an error, `void f<T: Named>(ref T n)` is right.
- An `extend ... with I` block must contain exactly the methods of `I`; methods with a
  body in the interface are optional.
- Built in until the standard library exists: `String`, `List<T>`, `Error`, and the
  interfaces `Drop` (`drop`), `Deepcopy` (`deepcopy`), `From<E>` (`from`).
- A name can be written with its module or namespace in front (`shapes::area`); see
  "Modules and packages" and "Namespaces".

## Provisional rules chosen while writing the type checker

- A function that returns a value must end with `return`. The value of the last statement
  of a function body is not returned implicitly.
- A function returning `T!E` may `return` a `T` or an `E`: `return Error::NotFound;`.
- A string literal is a `str`. It does not become a `String` by itself, because that would
  allocate invisibly: write `new String("text")`.
- A whole-number literal fits any integer or float type; a decimal literal fits any float type.
- Widening keeps the kind: signed to larger signed, unsigned to larger unsigned, float to
  larger float. `uint8` to `int` needs `as`.
- `as` converts between numbers, `char` and whole numbers, `bool` to a whole number, and
  between pointers and whole numbers.
- Calling an `extern` function and following a `ptr` with `*` need an `unsafe` block.
- Only a `mut` variable can be assigned to or passed with `borrow`. A variable declared
  without a value (`int x;`) may be assigned later without `mut`.
- Nothing can be changed through a `ref`; a method with `borrow self` needs a `borrow` receiver.
- `copy` is rejected for a type that implements `Drop` or contains `String`, `List`, `Error`,
  a `heap<T>` or a `borrow`. `deep` needs `Deepcopy`.
- `switch by` over an enum must name every variant or have `default`; over a
  `dynamic<...>` only the listed variants may and must appear; over other values (except
  `bool` with both cases) it needs `default`.
- `if` and `switch by` branches may have different types when the value is not used.
- A `type` or `enum` may not contain itself except behind `heap<T>`, `ptr<T>` or a list.
- `==` and `!=` work on any two values of the same type. Two `heap<T>` are equal when
  what they hold is.

Not checked yet: methods of `String`, `List`, `str` and slices. Their results have an
unknown type, which fits everywhere.

## Interfaces and generics: rules as implemented

- A call of a generic function checks its bounds: `max(true, false)` is rejected when `bool`
  does not implement `Ordered`. A generic caller must declare the bound itself (`<U: Ordered>`).
- A generic type checks its bounds wherever it is named: `Sorted<bool>` for `type Sorted<T: Ordered>`.
- Built-in types get an interface the same way as others: `extend int with Ordered { ... }`.
- A bound is satisfied by an interface that requires it: `U: Ordered` is enough where
  `Equal` is wanted, if `interface Ordered: Equal`.
- `extend T with I` must also implement every interface `I` requires.
- A method in `extend T with I` must repeat the interface's signature exactly: `self` mode,
  parameter modes and types, result mode and type. `Self` and `T` are interchangeable.
- The built-in interfaces have fixed signatures: `void drop(borrow self)`,
  `T deepcopy(ref self)`, `T from(move E)`.
- Copying a generic value (`copy value`, or a `copy T` parameter) is allowed inside the
  function and checked at every call: the type the function is used with must be copyable.
  The requirement passes through generic callers.
- A `copy` parameter of a type that owns a resource is an error at the declaration; a
  `deep` parameter needs `Deepcopy`, for a generic `T` as the bound `T: Deepcopy`.
- An interface can have generic parameters: `interface Seq<T> { ref T at(ref self, copy int index); }`.
  A type implements it for some arguments, `extend<T> List<T> with Seq<T>` or
  `extend Bag with Seq<int>`, and an interface can require one with arguments,
  `interface Contiguous<T>: Seq<T>`, which the implementing type then implements as
  well. As a bound it is written with its arguments: `<T, C: Seq<T>>`.
- A method with a body in a generic interface works for every type that implements
  the interface: in the body, the interface's parameters are the arguments with which
  the type implements it. For a `List<int>` and `extend<T> List<T> with Seq<T>`, the
  `T` of a method of `Seq` is `int`. The same holds for the methods of an interface
  that the bound of a generic parameter requires.
- A generic argument that only a bound names follows from the others: with
  `int count<T, C: Seq<T>>(ref C c)`, `count(ref list)` for a `List<int>` makes `C` a
  `List<int>` and, through how a `List<int>` implements `Seq`, `T` an `int`. It also
  follows through a generic parameter of the caller, from the caller's own bounds.
- A type can implement one generic interface for several arguments. Then a call
  whose argument follows from a bound cannot tell which is meant: "`count` cannot
  tell which `Seq` of `Twice` is meant, as it implements `Seq<int>` and `Seq<bool>`:
  write the generic arguments out, as in `name::<...>(...)`". Written out, as
  `count::<int, Twice>(ref twice)`, it is fine.
- A `for` loop walks a generic parameter by position when an interface of its bounds
  has `int len(ref self)` and `ref T at(ref self, copy int index)`
  (`for (T x in ref c)`), and takes values out of it when one has
  `T? next(borrow self)` (`for (T x in borrow it)`).
- A generic interface cannot yet be used as the type of a value: `heap<Seq<int>>` is
  an error. Use a generic parameter with the bound instead.
- Whether a value of a generic type is copied with its parameter follows from its
  fields. A `Handle<T>` of two numbers can be copied whatever `T` is, so a function
  that takes a `copy Handle<T>` works for a `T` that cannot be copied. A `Pair<T>` of
  two `T` is copied only where `T` can be.
- A generic argument that only a literal decides follows the type the result of the
  call is wanted as: `Box<float32> b = wrap(0.5);` makes the `T` of `wrap` a
  `float32`, and so does a result that is returned, assigned or passed on as one.
  Where nothing decides it, a decimal literal is a `float` and a whole one an `int`.
- A function of an interface that takes no `self` belongs to the type, not to a
  value: `interface Number { Self zero(); }`. It is called with the type in front,
  `Money::zero()`, also on a built-in type, `int8::largest()`, `float32::epsilon()`,
  and on a generic parameter whose bound has it: with `<T: Number>`, `T::zero()` is the
  zero of whatever `T` stands for.
- `auto` is accepted for: `Deepcopy`, when every field or payload can be deep-copied;
  `Drop`; `From<E>`, on an enum with exactly one variant that carries just an `E`, which
  then wraps the error; and a user interface whose methods all have bodies.

## Code generation

The compiler generates LLVM IR and has clang turn it into a program:
`hklc build file.hkl [-o program]`. `hklc run file.hkl` builds and runs.

- The IR is an in-between step that nobody needs to see. It is written where temporary
  files go and removed after the build; the only thing a build leaves is the program
  (and, for `--debug`, what the debugger needs). `hklc build --keep-llvm` leaves the IR
  of the whole program next to it as `program.ll`, and `hklc emit-llvm` prints it.
- A program is compiled in units: every file is one, and so is every
  `namespace name { ... }` in a file (one inside another is a unit of its own too). Each
  unit becomes IR and an object file of its own; clang compiles them at the same time,
  and they are linked into the program. How that works is described under "The
  compiler".
- The runtime (memory, output, the checks that stop a program) is hkl code in the
  built-in declarations and is compiled like everything else, as the unit
  `std.builtin`. The only thing a program is linked with is the C library.
- Every function without generic parameters is compiled, in the unit that declares
  it, whether the program calls it or not; the linker leaves out what nothing uses.
  Generic code is compiled where it is used: each unit that uses `List<Token>`, or
  `max` for `int`, has its own copy, and the linker keeps one.

- clang is the only tool needed. The IR is written for the LLVM the clang on the
  machine has: `ptr` for every pointer from LLVM 15 on, `i8*` with casts before that.
  `HKL_LLVM_POINTERS=opaque` or `=typed` decides by hand.
- `HKL_CC` names another compiler that reads LLVM IR and C, for example
  `HKL_CC="zig cc"`.
- Targets are 64-bit. No target is written into the IR; clang builds for its own,
  or for what `--target` names:
  `hklc build --target x86_64-linux-musl file.hkl -o program`. The text after
  `--target` goes to the C compiler as it is (`-target ...`), so it is written the
  way that compiler wants it; it has to say `windows`, `linux` or `macos` (or
  `darwin`, `apple`, `mingw`) somewhere, which is how hkl knows the system. With it,
  `on_windows()` and `on_macos()` in the program, the C names given for one system
  (`as "write" windows "_write"`), the ending of the program and what it is linked
  with are those of that system, not of the machine the compiler runs on. The C
  compiler has to be able to build for it: `HKL_CC="zig cc"` can for every system
  from any one; clang alone needs the C library of the other system. `run` takes no
  `--target`. For the commands that only print code (`ir`, `emit-llvm`), the name of
  the system is enough: `hklc ir --target linux file.hkl`.
- The generated code is the same for every processor of a system. A Linux program
  for x64 and one for arm64 come from the same IR.
- On Windows a program carries its own copy of the C library, so it runs on any
  machine; that copy is about 108 KB, also for a program that does nothing. What the
  hkl code itself adds is small: about 1 KB for a program that prints one line, since
  everything that is not used is left out. `--shared-libc` uses the C library that is
  installed on the machine instead: about 10 KB, but the program then needs the
  Visual C++ runtime where it runs. On other systems the C library is always shared.

Supported: all number types except `float128`/`float256`, `bool`, `char`, `str`,
`type`, `enum`, `ptr<T>`, `ref`/`borrow`, `T?`, `T!`, `?`, `none`, `From` (written or `auto`),
functions, methods, constructors, field initialisers, `switch by` (enums, numbers, strings, `T?`, `T!`),
`if`, `while`, `for` over a range, `break`, `continue`, blocks as values, mode blocks,
`unsafe`, `extern "C"`, `heap` variables, `Drop`, and `deep` with `Deepcopy`.

Generics are supported: generic functions, generic types, methods of generic types,
methods called through an interface bound, and methods whose body is written in the
interface.

Arrays (`T[N]`), slices (`T[]`), indexing, array literals, and `for` over an array, a slice
or a list are supported. An index into an array, slice or list is checked; out of range
stops the program with exit code 101.

Also supported: tuples (`(int, bool) pair = (5, true);`, `pair.0`), ranges that take a
part of an array, slice or text (`xs[1..4]`, `text[0..5]`), a single byte of a text
(`text[4]`), `heap<T>` values, and `==` / `!=` on every type.

Not supported yet, and reported as such: `float128` and `float256`, which are reserved
for later.

A `float16` is a `half` in LLVM, 2 bytes. It is only stored and moved as one: it is
converted by two functions of the runtime (`hkl_half_to_float`, `hkl_double_to_half`,
rounding to the nearest, ties to even), and computed with and compared as a `float32`,
which gives the same results. So a program needs nothing from a C compiler's library
for it. It is printed and written into a `format` text as a `float32` is.

Rules that came with these:

- `heap value` moves a value into its own allocation and gives a `heap<T>`:
  `heap<Node>? next = heap new Node(2, none);`. A `heap<T>` owns its allocation and frees
  it when it dies. Its fields and methods are used like those of `T`, `*boxed` reads or
  writes the value, and a reference to it can be used as a reference to `T`. This is how
  a `type` or `enum` contains itself.
- `==` and `!=`: a type that implements the built-in interface `Equal`
  (`bool equal(ref self, ref Self other)`) decides for itself. Every other `type`, `enum`,
  tuple, array, `T?` and `T!` is compared part by part. `String` and `List` implement
  `Equal` and compare by content.
- `xs[a..b]` and `text[a..b]` are views; out-of-range bounds stop the program.
- `<`, `>`, `<=` and `>=` work on numbers and characters, and on every type that implements
  the built-in interface `Ordered` (`bool less(ref self, ref Self other)`). Text has it,
  ordered byte by byte. In generic code the operators need the bound `T: Ordered`.
- A module-level variable can have any starting value: `int limit = 10 * 2;`,
  `String name = new String("x");`. They get their values when the program starts, in the
  order they are declared, before `main` runs, and are released when `main` returns, the
  last one first. A module-level variable cannot be moved.

Rules that came with collections:

- `value[i]` on a `type` calls its `at` method, which must return a reference:
  `ref T at(ref self, copy int index)`. It is used for reading and for `value[i] = x`.
- `for (T x in ref value)` works on any `type` that has `len` and `at` methods.
- `for (T x in borrow value)` works on any `type` that has a method
  `T? next(borrow self)`: the loop takes values until `next` gives `none`. This is how
  something hands out values that it works out as it goes, or that it gives away.
  Each value belongs to the round of the loop it came in: it can be moved on, and is
  released at the end of the round otherwise. The thing that hands them out is changed
  by the loop, so it is passed with `borrow`, or made right there:
  `for (String word in new Words(text)) { ... }`.
- The loop variable and the names in a `switch by` arm are views: the collection or value
  keeps owning what they show.
- An array passed where a slice is expected becomes a view of all its elements.
- `(ref xs).len()` works on arrays and slices.
- A `ptr<T>` can be indexed inside `unsafe`: `data[i]`. There is no check.
- What a raw pointer leads to is not tracked. Writing through one does not release the old
  value, and `move data[i]` takes the value out without marking anything. This is what
  `List` is built on.
- `size_of::<T>()` gives the size of a `T` in bytes.
- `panic("message")` stops the program with exit code 101.

How it works:

- Generic code is compiled once per set of type arguments it is used with. `max(3, 9)` and
  `max(a_money, b_money)` become two functions; `Pair<int, bool>` and `Pair<bool, int>`
  become two struct types. Only what the program uses is generated.
- A method call on a generic parameter is resolved when the copy is generated, so it is a
  direct call with no lookup at run time.
- A value of a generic type `T` may own something, so it is moved wherever a value
  that owns something would be: returned, or used as the value of a block, it is gone
  afterwards, and a part of something else cannot be handed out that way. `copy x`, or
  a function declared `copy T name(...)`, copies instead; the function can then only
  be used with types that can be copied, which is checked where it is called.
- Generic arguments follow from the arguments of a call, or from the type a value is stored
  into (`Maybe<int> m = Maybe::Nothing;`). Where neither decides them, the compiler asks
  for them to be written out, as in `name::<int>(...)`.
- A `switch by` pattern never repeats generic arguments: `Maybe::Just value`, not
  `Maybe<int>::Just value`.
- A function with `dynamic<...>` parameters is compiled once per combination of variants,
  never in a general form. Inside a copy, a `switch by` on that parameter compiles to just
  the arm for its variant, without a test, and calls that pass the parameter on go straight
  to the matching copy. A caller that knows the variant (it writes `Shape::Circle(...)`, or
  holds a narrowed value) calls the copy directly; any other caller tests the tag once.
- The local form (`dynamic<Shape::Circle, Shape::Rect> x = s;`) is still compiled as a
  plain enum value, except that a local narrowed to one variant counts as known.
- Destructors: a variable whose type implements `Drop`, or contains such a type, is
  released at the end of its scope, and before `return`, `break`, `continue` and `?`.
  `move x` and `return x` hand the value on instead. A by-value parameter is released by
  the function that received it. Assigning to a variable releases its old value first.
- A call result that nobody takes is released right away.
- Temporaries: a value that owns something and is not stored in a variable (the result of
  a call, a deep copy, a value made only to be passed by reference) is released at the end
  of its statement, unless something took it over by value before that. So
  `look(ref make())`, `make().number()` and `switch by maybe() { ... }` release what they
  made. A temporary passed by value belongs to the callee from the call on: if a later
  argument leaves early with `?`, the temporary is still released.
- In a declaration, temporaries live to the end of the block, so
  `ref Res r = ref make();` and `str view = (ref text()).as_str();` stay valid.
- `x?` takes the value out of `x`, like a move, unless it can simply be copied.
- Leak check: with the environment variable `HKL_LEAK_CHECK` set, a program that ends
  with memory it allocated and never freed says so and exits with code 102. The
  compiler's own end-to-end tests all run with it on. It counts what `heap`, `List` and
  `String` allocate, not what a program takes from C itself (`malloc` through `extern`).
- A part can be taken out of a temporary: `String name = make_person().name;` moves the
  name out and releases the rest of the person right away. This works through fields and
  tuple parts (`make_pair().0`, `make_outer().inner.name`, `maybe_person()?.name`).
  It is refused for a type with its own `drop`, which needs the whole value, and through
  a `heap<T>` or an array; store the value in a variable first in those cases.
- `main` may return `void`, a number (the exit code), or a `T!` (exit code 1 on error).
- `main` takes no parameters, or the arguments the program was started with:
  `int main(copy str[] args)`. `args[0]` is the name of the program.
- When `main` fails with one of the built-in errors, the message names it, as in
  "main returned the error NotFound".
- Unary `-` is checked like the other arithmetic: negating the smallest number of a type
  stops the program.
- `+`, `-`, `*`, `/` and `%` on whole numbers stop the program (exit code 101) when the
  result does not fit the type or the divisor is zero. `hklc build --release` and
  `hklc run --release` leave these checks out.

How values are represented:

- Every variable, and every temporary that owns something, has a stack slot; plain
  intermediate values are SSA values. clang's optimiser turns the slots into registers.
- A `type` is a struct. An `enum` is a 32-bit tag followed by room for its largest
  variant. `ref`, `borrow`, `ptr<T>` and `heap<T>` are pointers. `T?` is a flag and a
  value, `T!` a flag, a value and an error. A slice and a `str` are a pointer and a
  length. A function value is a pointer to what it captured and a pointer to its code.
- hkl functions pass and return all of these by value.
- Across `extern "C"` only numbers and pointers go by value. Any other argument is
  handed to the C function as a pointer to a copy, and a result that is not a number
  or pointer is written through a pointer passed in front of the other arguments: the
  hkl declaration `str name_of(copy int id)` is the C function
  `void name_of(hkl_str* out, int64_t id)`. A `ref T` parameter is a `T*` in C, as before.
- A parameter of an `extern "C"` function may be a function:
  `void walk(copy function<int(copy int, copy ptr<int>)> visit)`. It is a plain C
  function pointer. The argument has to be a function named right there, whose
  parameters and result are numbers and pointers; a closure or a variable that holds a
  function cannot go to C, because C would not get what it captured.
- Arithmetic on whole numbers uses LLVM's overflow-checking operations; `--release`
  generates the plain ones.
- The function of the runtime that stops the program is marked `cold` and `noinline`
  for LLVM. A check that may stop the program (an index, a `Checked` value, `panic`)
  is then a compare and a jump to a call at the end of the function, out of the way
  of the work, so the code that checks stays small enough to be put in line where it
  is used.
- A `Vector<T, N>` is the LLVM vector `<N x T>` inside a packed struct, `<{ <N x T> }>`,
  which gives it alignment 1: memory from `malloc` is only aligned for 16 bytes. A
  `bool` lane is an `i8` that is 0 or 1. A whole-number lane is checked by working out
  whether it fits, not with LLVM's overflow operations on vectors, which LLVM 12 cannot
  always compile; a mask is tested by reading its lanes as the bits of one number.
- `hklc build --debug` adds debug information to the IR: every function, the line of
  every statement, and every variable with its type.

The built-in declarations and the standard library are described under "Modules and packages".
`List` and `String` use `unsafe`, `ptr<T>` and the built-in functions for raw memory
(`hkl_mem_alloc`, `hkl_mem_realloc`, `hkl_mem_free`), the way Rust's standard library does.

## The compiler

The compiler is written in hkl. Its source is the package in `src/`.

- **Building it.** It takes a compiler to build the compiler, so `bootstrap/` holds the
  LLVM IR that the compiler writes for its own source. `bootstrap.ps1` (or
  `bootstrap.sh`) lets clang turn that into a first compiler, which builds the real one
  from `src/` into `build/hklc`. Nothing but clang is needed. With `-Update` (`update`)
  the script writes `bootstrap/` anew; that is done, and committed, when `src/` starts
  to use something the compiler in `bootstrap/` does not know. The IR is written for
  one system, so `bootstrap/` holds it three times, for Windows, Linux and macOS, each
  in both ways LLVM writes pointers. Any machine writes all of them (`ir --target`),
  and writes the same bytes as any other.
- **For other machines.** `dist.ps1` (or `dist.sh`) builds the compiler and the
  language server for Windows, Linux and macOS, each for x64 and arm64, and packs
  each pair into an archive in `dist/` (`hkl-linux-x64.tar.gz`, `hkl-windows-arm64.zip`,
  ...). It uses `zig cc` for that. The programs for Linux carry their C library
  (musl) and run on every Linux. What is in an archive needs nothing installed to run,
  and clang to build programs. Run so far, with all tests: Windows x64, Linux x64,
  and Linux arm64 under emulation. The programs for macOS and for Windows on arm64
  are built but have not been run.
- **Stages.** Reading the files of a program and linking them into one module (which
  gives every declaration in a namespace, and every name that more than one file
  declares, a name of its own that ends in the file and the namespaces, such as
  `area__m3__shapes__geo`, and puts the declarations of each `namespace` among the
  others), name resolution, putting in constants, aliases, `format` and `auto`, the type checker, the
  borrow checker, and code generation to LLVM IR, which clang compiles. A program
  relies on the C library and nothing else; the runtime is written in hkl, in
  `std/builtin.hkl`. Checking is done for the whole program at once; only compiling
  is done unit by unit.
- **Units.** Every file and every `namespace` block is a unit, named after its
  package, the path of its module in the package and its namespaces:
  `app.geometry.shapes`, `app.geometry.shapes$geo`, `std.list`. The package's name is
  what `name = "..."` in its `hkl.toml` says, else the name of its directory; two
  packages of one program with the same name get `_2`, `_3`, ... in the order they
  are found. In the generated code, a declaration is named after its unit and its
  name as written (`hkl_f_app.geometry.shapes$geo.area`), so the name never depends on
  what other files declare; the built-in declarations, the `main` of the program and
  C functions keep their names. The start of the program (the C `main`, and what gives
  the module-level variables their values and releases them) is a unit of its own,
  `program`.
- **What a unit holds.** Its own functions, methods (those of an `extend` block
  belong to the unit of the block), closures and tasks, and its module-level variables,
  each with a function that gives it its value. The types it uses, the texts written
  in it, and the generic code, interface tables and functions that release, copy and
  compare values that it uses are in it too: such shared code is in every unit that
  uses it (`linkonce_odr`, with a comdat where the object files have them), and the
  linker keeps one copy. What another unit declares is only declared. So the IR of a
  unit depends on its own source and on the declarations it uses from others, and on
  nothing else: changing the body of a function in one file changes no other unit,
  unless that unit uses generic code of the file.
- **The cache.** The object file of a unit is kept in a cache under a key made from
  the unit's IR, the options that change what clang makes of it (`--release`, the
  target, the form of pointers, the command that starts clang) and what
  `clang --version` says. The same IR always gives the same object, so nothing else
  has to be tracked, and an object of the cache is never out of date. Only the units
  that the cache does not have are compiled, as many at a time as the machine has
  processors; then all objects are linked. The cache is a directory of the user's,
  shared by every program, so the units of the standard library are compiled once on
  a machine: what `HKL_CACHE` names, else `%LOCALAPPDATA%\hkl\cache` on Windows and
  `$XDG_CACHE_HOME/hkl` or `~/.cache/hkl` elsewhere. An object is written under a
  name of its own and then renamed, so compilers that run at the same time never see
  half of one. The cache also remembers what clang says about its version (under the
  path and size of its program) and which linker it starts with which words, so a
  build that finds everything in the cache does not start clang at all (unless C
  files of `[link]` are compiled along); if the remembered linker fails, clang links
  instead, and it is asked again the next time.
  Nothing is ever removed from the cache by itself: `hklc cache clear` empties it.
- **Commands.** `check`, `emit-llvm`, `build [-o exe]`, `run`, with `--release`,
  `--debug`, `--shared-libc`, `--keep-llvm` and `--target <system>`. `--no-cache` compiles every unit and
  leaves the cache alone, and so does the environment variable `HKL_NO_CACHE` set to
  anything but `0`; `--verbose` says of every unit whether it was compiled or came
  from the cache, and how long the steps took. `hklc cache` says where the cache is,
  how many compiled units it holds and how big they are; `hklc cache clear` empties
  it. A `--debug` build compiles the whole program as one text, as its debug
  information belongs to the whole program, and does not use the cache. A `--release`
  build does the same, for speed: only within one text can a call from one file into
  another be put in line, which a call between units never is. It takes longer to
  build for that. Each stage
  can also print its result in a fixed form: `tokens`, `tree`, `linked`, `resolved`,
  `expanded`, `typed`, `borrowed`, `ir`. `ir` prints the whole program as one text
  that clang can compile by itself, which is what `bootstrap/` holds;
  `hklc ir --units <dir> file.hkl` writes the text of every unit into `<dir>`, one
  `.ll` file per unit, the way a build compiles them.
- **The standard library** is part of the compiler (`embed`); if `HKL_STD` names a
  directory, it is read from there instead.
- **Tests.** `tests/cases` holds programs, each with a `.expect` file that says what
  `hklc check` prints for it and, for a program that is run, what it prints and how it
  ends. `tests/runner.hkl` does all of them; `test.ps1` (`test.sh`) builds and runs it,
  checks the examples, and says whether `bootstrap/` is up to date for all three
  systems.
- **The language server** for editors is written in hkl too, in `lsp/server`, on top
  of the compiler's own stages.
- **History.** The first compiler was written in Rust: it first emitted C, then LLVM IR.
  The compiler in hkl was ported from it stage by stage and compared with it on every
  test program until both wrote the same LLVM IR, text for text. The Rust compiler is
  no longer in the repository; it is in its history.

## Open questions

- Exact contents of the built-in `Error` enum: to be extended while writing the standard library.
- Standard library scope needed for self-hosting.
- Package versions and downloading packages: deferred.
- Concurrency, still to be decided:
  - the usual stack size of a task;
  - whether a group can be a field of a type.
