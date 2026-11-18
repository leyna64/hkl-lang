//! Writing LLVM IR: instructions, blocks, stack slots, calls, and the fixed text that
//! every program starts with. Everything that depends on how pointers are written is
//! in this file.

use crate::token::Span;
use crate::typeck::Ty;

use super::{FnState, Gen};

/// The whole-number types that have checked arithmetic: name, bits, signed.
const INTS: [(&str, u32, bool); 8] = [
    ("int8", 8, true),
    ("int16", 16, true),
    ("int32", 32, true),
    ("int64", 64, true),
    ("uint8", 8, false),
    ("uint16", 16, false),
    ("uint32", 32, false),
    ("uint64", 64, false),
];

impl<'a> Gen<'a> {
    // ----- instructions and blocks -----

    /// Writes one instruction into the current block.
    pub(super) fn ins(&mut self, text: impl AsRef<str>) {
        if self.terminated {
            // Code after a `return` or `break`. It is never run, but it needs a block.
            let label = self.fresh("dead");
            self.out.push_str(&format!("{label}:\n"));
            self.terminated = false;
        }
        self.out.push_str("  ");
        self.out.push_str(text.as_ref());
        if let Some(loc) = &self.dbg_loc {
            self.out.push_str(", !dbg ");
            self.out.push_str(loc);
        }
        self.out.push('\n');
    }

    /// Writes an instruction that gives a value, and returns the name of that value.
    pub(super) fn def(&mut self, rhs: impl AsRef<str>) -> String {
        let name = format!("%{}", self.fresh("t"));
        self.ins(format!("{name} = {}", rhs.as_ref()));
        name
    }

    /// Starts the block `label`. The block before it runs on into it.
    pub(super) fn start(&mut self, label: &str) {
        if !self.terminated {
            self.ins(format!("br label %{label}"));
        }
        self.out.push_str(&format!("{label}:\n"));
        self.terminated = false;
    }

    pub(super) fn br(&mut self, label: &str) {
        self.ins(format!("br label %{label}"));
        self.terminated = true;
    }

    pub(super) fn cond_br(&mut self, cond: &str, yes: &str, no: &str) {
        self.ins(format!("br i1 {cond}, label %{yes}, label %{no}"));
        self.terminated = true;
    }

    /// Leaves the function. `value` is the type and value, or `void`.
    pub(super) fn ret(&mut self, value: &str) {
        self.ins(format!("ret {value}"));
        self.terminated = true;
    }

    // ----- memory -----

    /// With typed pointers, a pointer has to be given the type of what it points at
    /// before it is used.
    fn as_pointer_to(&mut self, ptr: &str, ll: &str) -> String {
        if self.options.opaque_pointers { ptr.to_string() } else { self.def(format!("bitcast i8* {ptr} to {ll}*")) }
    }

    fn ptr_to(&self, ll: &str) -> String {
        if self.options.opaque_pointers { "ptr".to_string() } else { format!("{ll}*") }
    }

    /// The other way round: a pointer with a type, as the plain pointer all values use.
    fn untyped(&mut self, ptr: String, ll: &str) -> String {
        if self.options.opaque_pointers { ptr } else { self.def(format!("bitcast {ll}* {ptr} to i8*")) }
    }

    /// A new stack slot for a value of type `ll`. Slots are made once, when the
    /// function starts, however often the code that uses them runs.
    pub(super) fn alloca(&mut self, ll: &str) -> String {
        let slot = format!("%{}", self.fresh("slot"));
        self.allocas.push_str(&format!("  {slot} = alloca {ll}\n"));
        if self.options.opaque_pointers {
            return slot;
        }
        let plain = format!("%{}", self.fresh("slot"));
        self.allocas.push_str(&format!("  {plain} = bitcast {ll}* {slot} to i8*\n"));
        plain
    }

    /// A new flag that says whether something still owns its value. It starts out
    /// false, also on paths that never reach the code that sets it.
    pub(super) fn flag_slot(&mut self) -> String {
        let slot = format!("%{}", self.fresh("live"));
        self.allocas.push_str(&format!("  {slot} = alloca i1
  store i1 false, {} {slot}
", self.ptr_to("i1")));
        if self.options.opaque_pointers {
            return slot;
        }
        let plain = format!("%{}", self.fresh("live"));
        self.allocas.push_str(&format!("  {plain} = bitcast i1* {slot} to i8*
"));
        plain
    }

    pub(super) fn load(&mut self, ll: &str, ptr: &str) -> String {
        let from = self.as_pointer_to(ptr, ll);
        let pointer = self.ptr_to(ll);
        self.def(format!("load {ll}, {pointer} {from}"))
    }

    pub(super) fn store(&mut self, ll: &str, value: &str, ptr: &str) {
        let to = self.as_pointer_to(ptr, ll);
        let pointer = self.ptr_to(ll);
        self.ins(format!("store {ll} {value}, {pointer} {to}"));
    }

    /// A pointer to part `index` of the struct of type `ll` at `ptr`. `part` is the
    /// type of that part.
    pub(super) fn field(&mut self, ll: &str, ptr: &str, index: usize, part: &str) -> String {
        let from = self.as_pointer_to(ptr, ll);
        let pointer = self.ptr_to(ll);
        let found = self.def(format!("getelementptr {ll}, {pointer} {from}, i32 0, i32 {index}"));
        self.untyped(found, part)
    }

    /// A pointer to element `index` (an `i64`) of the elements of type `ll` that start
    /// at `ptr`.
    pub(super) fn element(&mut self, ll: &str, ptr: &str, index: &str) -> String {
        let from = self.as_pointer_to(ptr, ll);
        let pointer = self.ptr_to(ll);
        let found = self.def(format!("getelementptr {ll}, {pointer} {from}, i64 {index}"));
        self.untyped(found, ll)
    }

    /// How many bytes a value of type `ll` takes, as an `i64` constant.
    pub(super) fn size_of(&self, ll: &str) -> String {
        let pointer = self.ptr_to(ll);
        format!("ptrtoint ({pointer} getelementptr ({ll}, {pointer} null, i32 1) to i64)")
    }

    // ----- calls -----

    /// Calls a function by name. Every argument is its type and its value. Returns the
    /// result, or nothing for `void`.
    pub(super) fn call(&mut self, ret: &str, callee: &str, args: &[(String, String)]) -> String {
        let list: Vec<String> = args.iter().map(|(ll, op)| format!("{ll} {op}")).collect();
        let call = format!("call {ret} {callee}({})", list.join(", "));
        if ret == "void" {
            self.ins(call);
            String::new()
        } else {
            self.def(call)
        }
    }

    /// Calls the function a pointer leads to.
    pub(super) fn call_pointer(&mut self, ret: &str, pointer: &str, args: &[(String, String)]) -> String {
        if self.options.opaque_pointers {
            return self.call(ret, pointer, args);
        }
        let params: Vec<String> = args.iter().map(|(ll, _)| ll.clone()).collect();
        let fn_ll = self.fn_ll(ret, &params);
        let callee = self.def(format!("bitcast i8* {pointer} to {fn_ll}*"));
        self.call(ret, &callee, args)
    }

    /// A function as a pointer value. `ret` and `params` are its type.
    pub(super) fn fn_pointer(&self, name: &str, ret: &str, params: &[String]) -> String {
        if self.options.opaque_pointers {
            format!("@{name}")
        } else {
            format!("bitcast ({}* @{name} to i8*)", self.fn_ll(ret, params))
        }
    }

    /// A module-level variable of type `ll`, as a pointer value.
    pub(super) fn global_pointer(&self, name: &str, ll: &str) -> String {
        if self.options.opaque_pointers { format!("@{name}") } else { format!("bitcast ({ll}* @{name} to i8*)") }
    }

    /// A text written in the program, as a `str` constant.
    pub(super) fn str_const(&mut self, text: &str) -> String {
        let len = text.len();
        let name = match self.string_names.get(text) {
            Some(name) => name.clone(),
            None => {
                let name = format!(".str.{}", self.string_names.len());
                let mut bytes = String::new();
                for byte in text.bytes() {
                    match byte {
                        b'"' | b'\\' => bytes.push_str(&format!("\\{byte:02X}")),
                        0x20..=0x7E => bytes.push(byte as char),
                        _ => bytes.push_str(&format!("\\{byte:02X}")),
                    }
                }
                self.strings.push_str(&format!("@{name} = private unnamed_addr constant [{len} x i8] c\"{bytes}\"\n"));
                self.string_names.insert(text.to_string(), name.clone());
                name
            }
        };
        let pointer = self.global_pointer(&name, &format!("[{len} x i8]"));
        format!("{{ {p} {pointer}, i64 {len} }}", p = self.p())
    }

    // ----- functions -----

    /// Sets the function that is being written aside and starts a new one.
    pub(super) fn enter_fn(&mut self, ret: Ty) -> FnState {
        FnState {
            out: std::mem::take(&mut self.out),
            allocas: std::mem::take(&mut self.allocas),
            terminated: std::mem::replace(&mut self.terminated, false),
            scopes: std::mem::replace(&mut self.scopes, vec![Vec::new()]),
            loops: std::mem::take(&mut self.loops),
            ret: std::mem::replace(&mut self.ret, ret),
            owned: std::mem::take(&mut self.owned),
            defer: self.defer.take(),
            call_consumes: std::mem::take(&mut self.call_consumes),
            dbg_scope: self.dbg_scope.take(),
            dbg_loc: self.dbg_loc.take(),
            dbg_line: std::mem::replace(&mut self.dbg_line, 0),
        }
    }

    /// Ends the function being written and goes back to the one set aside. Returns the
    /// finished function. `head` is everything of its first line up to the `{`.
    pub(super) fn leave_fn(&mut self, saved: FnState, head: &str, ret_ll: &str) -> String {
        // A function that hands something back always ends in a `return`; this is for
        // the ones that do not, and for code after the last `return`.
        if !self.terminated {
            if ret_ll == "void" {
                self.ret("void");
            } else {
                self.ret(&format!("{ret_ll} zeroinitializer"));
            }
        }
        let dbg = match &self.dbg_scope {
            Some(scope) => format!(" !dbg {scope}"),
            None => String::new(),
        };
        let text = format!("{head}{dbg} {{\nentry:\n{}{}}}\n\n", self.allocas, self.out);
        self.out = saved.out;
        self.allocas = saved.allocas;
        self.terminated = saved.terminated;
        self.scopes = saved.scopes;
        self.loops = saved.loops;
        self.ret = saved.ret;
        self.owned = saved.owned;
        self.defer = saved.defer;
        self.call_consumes = saved.call_consumes;
        self.dbg_scope = saved.dbg_scope;
        self.dbg_loc = saved.dbg_loc;
        self.dbg_line = saved.dbg_line;
        text
    }

    // ----- for a debugger -----

    pub(super) fn node(&mut self, text: String) -> String {
        self.meta.push(text);
        format!("!{}", self.meta.len() - 1)
    }

    fn debugging(&self) -> bool {
        !self.options.debug.is_empty()
    }

    /// The file and the line of a position.
    pub(super) fn position(&self, span: Span) -> Option<(u32, u64)> {
        let file = self.options.debug.iter().rev().find(|file| file.start <= span.start)?;
        let line = file.line_starts.partition_point(|start| *start <= span.start).max(1);
        Some((file.start, line as u64))
    }

    /// Node 0 is the program as a whole; it is made before any other.
    fn dbg_unit(&mut self) {
        if !self.meta.is_empty() {
            return;
        }
        let first = self.options.debug.first().map(|file| file.start).unwrap_or(0);
        // The file node is made right after, so its number is known here.
        self.meta.push(
            "distinct !DICompileUnit(language: DW_LANG_C99, file: !1, producer: \"hklc\", isOptimized: false, runtimeVersion: 0, emissionKind: FullDebug)"
                .to_string(),
        );
        self.dbg_file(first);
        self.node("!DISubroutineType(types: !{null})".to_string());
    }

    pub(super) fn dbg_file(&mut self, start: u32) -> String {
        if let Some(node) = self.dbg_files.get(&start) {
            return node.clone();
        }
        let path = self.options.debug.iter().find(|file| file.start == start).map(|file| file.path.clone()).unwrap_or_default();
        let (directory, name) = match path.rfind('/') {
            Some(at) => (path[..at].to_string(), path[at + 1..].to_string()),
            None => (String::new(), path.clone()),
        };
        let node = self.node(format!("!DIFile(filename: \"{name}\", directory: \"{directory}\")"));
        self.dbg_files.insert(start, node.clone());
        node
    }

    /// Tells the debugger that a function named `name`, declared at `span`, starts.
    pub(super) fn dbg_function(&mut self, name: &str, span: Span) {
        if !self.debugging() {
            return;
        }
        let Some((file, line)) = self.position(span) else { return };
        self.dbg_unit();
        let file = self.dbg_file(file);
        let scope = self.node(format!(
            "distinct !DISubprogram(name: \"{name}\", scope: {file}, file: {file}, line: {line}, type: !2, scopeLine: {line}, spFlags: DISPFlagDefinition, unit: !0)"
        ));
        self.dbg_scope = Some(scope);
        self.dbg_line = 0;
        self.dbg_at(line);
    }

    fn dbg_at(&mut self, line: u64) {
        let Some(scope) = self.dbg_scope.clone() else { return };
        if line != self.dbg_line || self.dbg_loc.is_none() {
            self.dbg_line = line;
            self.dbg_loc = Some(self.node(format!("!DILocation(line: {line}, column: 1, scope: {scope})")));
        }
    }

    /// Says which hkl line the code that follows comes from.
    pub(super) fn mark_line(&mut self, span: Span) {
        if self.dbg_scope.is_none() {
            return;
        }
        if let Some((_, line)) = self.position(span) {
            self.dbg_at(line);
        }
    }

    /// The metadata at the end of the output.
    pub(super) fn metadata(&mut self) -> String {
        if self.meta.is_empty() {
            return String::new();
        }
        let version = self.node("!{i32 2, !\"Debug Info Version\", i32 3}".to_string());
        // Windows debuggers read CodeView, the others read DWARF.
        let format = if cfg!(windows) { "!{i32 2, !\"CodeView\", i32 1}" } else { "!{i32 2, !\"Dwarf Version\", i32 4}" };
        let format = self.node(format.to_string());
        let mut out = format!("!llvm.dbg.cu = !{{!0}}\n!llvm.module.flags = !{{{version}, {format}}}\n");
        for (i, node) in self.meta.iter().enumerate() {
            out.push_str(&format!("!{i} = {node}\n"));
        }
        out
    }

    // ----- what every program starts with -----

    /// The functions of the runtime that generated code calls, and arithmetic on whole
    /// numbers. That stops the program when a result does not fit its type or a
    /// division is by zero; a release build leaves the checks out.
    pub(super) fn preamble(&self) -> String {
        let p = self.p();
        let mut out = format!(
            "declare zeroext i1 @hkl_str_eq({p}, {p})\n\
             declare {p} @hkl_alloc(i64)\n\
             declare void @hkl_dealloc({p})\n\
             declare void @hkl_main_failed(i64)\n\
             declare void @hkl_set_args(i32, {p})\n\
             declare i64 @hkl_arg_count()\n\
             declare {p} @hkl_arg_list()\n\
             declare i64 @hkl_index(i64, i64)\n\
             declare void @hkl_range(i64, i64, i64)\n\
             declare void @hkl_overflow()\n\
             declare void @hkl_div_zero()\n\n"
        );
        let release = self.options.release;
        for (name, bits, signed) in INTS {
            let t = format!("i{bits}");
            let head = |op: &str| format!("define internal {t} @hkl_{op}_{name}({t} %a, {t} %b) alwaysinline {{\n");
            for (op, plain) in [("add", "add"), ("sub", "sub"), ("mul", "mul")] {
                out.push_str(&head(op));
                if release {
                    out.push_str(&format!("  %v = {plain} {t} %a, %b\n  ret {t} %v\n}}\n\n"));
                    continue;
                }
                let sign = if signed { 's' } else { 'u' };
                let pair = format!("{{ {t}, i1 }}");
                out.push_str(&format!(
                    "  %r = call {pair} @llvm.{sign}{op}.with.overflow.{t}({t} %a, {t} %b)\n  %o = extractvalue {pair} %r, 1\n  br i1 %o, label %bad, label %ok\nbad:\n  call void @hkl_overflow()\n  br label %ok\nok:\n  %v = extractvalue {pair} %r, 0\n  ret {t} %v\n}}\n\n"
                ));
            }
            for (op, plain) in [("div", "div"), ("rem", "rem")] {
                out.push_str(&head(op));
                let plain = format!("{}{plain}", if signed { 's' } else { 'u' });
                if release {
                    out.push_str(&format!("  %v = {plain} {t} %a, %b\n  ret {t} %v\n}}\n\n"));
                    continue;
                }
                out.push_str(&format!(
                    "  %z = icmp eq {t} %b, 0\n  br i1 %z, label %zero, label %some\nzero:\n  call void @hkl_div_zero()\n  br label %some\nsome:\n"
                ));
                if signed {
                    // The smallest number divided by -1 does not fit; the remainder is 0.
                    let special = if op == "div" {
                        format!("  %n = call {t} @hkl_sub_{name}({t} 0, {t} %a)\n  ret {t} %n\n")
                    } else {
                        format!("  ret {t} 0\n")
                    };
                    out.push_str(&format!("  %m = icmp eq {t} %b, -1\n  br i1 %m, label %minus, label %plain\nminus:\n{special}plain:\n"));
                }
                out.push_str(&format!("  %v = {plain} {t} %a, %b\n  ret {t} %v\n}}\n\n"));
            }
        }
        if !release {
            for (_, bits, signed) in INTS {
                let t = format!("i{bits}");
                let sign = if signed { 's' } else { 'u' };
                for op in ["add", "sub", "mul"] {
                    out.push_str(&format!("declare {{ {t}, i1 }} @llvm.{sign}{op}.with.overflow.{t}({t}, {t})\n"));
                }
            }
        }
        out
    }

    /// The names the generated code itself declares. A program that declares one of
    /// them again uses the same declaration.
    pub(super) fn reserve_runtime(&mut self) {
        for name in ["hkl_str_eq", "hkl_alloc", "hkl_dealloc", "hkl_main_failed", "hkl_set_args", "hkl_arg_count", "hkl_arg_list", "hkl_index", "hkl_range", "hkl_overflow", "hkl_div_zero"] {
            self.emitted.insert(format!("extern {name}"));
        }
    }
}
