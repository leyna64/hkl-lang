//! The borrow checker. It runs after the type checker and rejects programs
//! that would use memory wrongly. It never changes the generated code.
//!
//! Checked, one function at a time:
//!
//! - a variable is not used before it has a value, or after it was moved away;
//! - while a `borrow` of a variable is alive, the variable is not used otherwise;
//! - while a `ref` of a variable is alive, the variable is not changed or moved;
//! - a reference does not outlive what it points at: it is not returned from the
//!   function that owns the value, and not stored in something that lives longer;
//! - only whole variables are moved, not parts of them and not views.
//!
//! How it works. Every reference value carries "loans": which variables it points
//! into, and whether it may change them. A loan stays alive as long as some
//! variable holds it and that variable is still going to be used ("until its last
//! use"). Inside one call, the borrows of all arguments start together, after the
//! arguments themselves have been computed.
//!
//! Limits: borrows are tracked per variable, not per field, so borrowing `a.x`
//! borrows all of `a`. What is behind a `ptr<T>` is not tracked at all.

use std::collections::{HashMap, HashSet};

use crate::ast::*;
use crate::diag::Diag;
use crate::token::{PrimTy, Span};
use crate::typeck::{strip, InvokeKind, Naming, Ty, TypeInfo};

pub fn check(module: &Module, info: &TypeInfo, block_modes: &HashMap<Span, Mode>) -> Vec<Diag> {
    let mut c = Checker {
        structs: HashMap::new(),
        enums: HashMap::new(),
        info,
        block_modes,
        diags: Vec::new(),
        reported: HashSet::new(),
        vars: Vec::new(),
        scopes: Vec::new(),
        last_use: HashMap::new(),
        loops: Vec::new(),
        diverged: false,
        returns_view: false,
        returns_ref: false,
        globals: HashSet::new(),
        discard: false,
        loop_depths: Vec::new(),
        parts: vec![Vec::new()],
        invoke_call: None,
        invoke_args: Vec::new(),
        invoke_holder: None,
        invoke_sites: HashSet::new(),
        live_sites: HashSet::new(),
        fn_tasks: None,
    };
    for item in &module.items {
        match &item.kind {
            ItemKind::Type(d) => {
                c.structs.insert(&d.name, d);
            }
            ItemKind::Enum(d) => {
                c.enums.insert(&d.name, d);
            }
            ItemKind::Global(v) => {
                c.globals.insert(v.name.clone());
            }
            _ => {}
        }
    }
    for item in &module.items {
        match &item.kind {
            ItemKind::Fn(f) => c.function(f),
            ItemKind::Extend(ExtendDecl { body: ExtendBody::Methods(methods), .. }) => {
                for f in methods {
                    c.function(f);
                }
            }
            ItemKind::Interface(d) => {
                for f in &d.methods {
                    c.function(f);
                }
            }
            _ => {}
        }
    }
    c.diags.sort_by_key(|d| d.span.start);
    c.diags
}

/// A reference into a variable.
#[derive(Clone, Copy, PartialEq)]
struct Loan {
    /// The variable that is borrowed.
    on: usize,
    /// Whether the reference may change the variable (`borrow`) or only read it (`ref`).
    mutable: bool,
    /// The part of the variable that is borrowed: an index into the list of paths.
    /// 0 is the whole variable.
    part: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum State {
    /// Declared without a value, on at least one path to this point.
    Unset,
    Set,
    Moved,
    /// Moved on some path to this point, but not on all.
    MaybeMoved,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    /// The variable owns its value.
    Value,
    /// The variable is a `ref` to a value owned elsewhere.
    Shared,
    /// The variable is a `borrow` of a value owned elsewhere.
    Mut,
}

struct Var {
    name: String,
    /// How deeply nested the block is that declares it. Parameters are at 0.
    depth: usize,
    state: State,
    kind: Kind,
    /// A reference or view handed in by the caller. It may be returned.
    from_caller: bool,
    /// A name for a part of another value: a loop variable or a name in a `switch by` arm.
    view: bool,
    /// The loans this variable keeps alive.
    holds: Vec<Loan>,
    /// Its block has ended.
    dead: bool,
    /// Keeps the loans alive up to this position even without a later use.
    alive_until: u32,
    /// Stands for a value that is not stored in a variable. It is gone at the end of
    /// the statement that made it.
    temp: bool,
    /// The variable of a `for` loop over a range that the body cannot change: it has
    /// another value in every round.
    counter: bool,
    /// A group that tasks were put into, or what stands for the tasks of a function.
    tasks: bool,
    /// Stands for the place where a closure keeps what it captures.
    env: bool,
}

/// The state of every variable at one point of the function.
type Snapshot = Vec<(State, Vec<Loan>)>;

#[derive(Default)]
struct LoopCtx {
    breaks: Vec<Snapshot>,
    continues: Vec<Snapshot>,
}

struct Checker<'a> {
    structs: HashMap<&'a str, &'a TypeDecl>,
    enums: HashMap<&'a str, &'a EnumDecl>,
    info: &'a TypeInfo,
    block_modes: &'a HashMap<Span, Mode>,
    diags: Vec<Diag>,
    /// Messages already given, so a loop body checked twice reports each problem once.
    reported: HashSet<(u32, String)>,

    // The function being checked.
    vars: Vec<Var>,
    scopes: Vec<Vec<usize>>,
    /// For every variable name, the position of its last mention. A mention inside a
    /// loop counts as the end of that loop, because the loop may run again.
    last_use: HashMap<String, u32>,
    loops: Vec<LoopCtx>,
    /// Control cannot reach the current point: after `return`, `break` or `continue`.
    diverged: bool,
    /// The function hands back a reference or a view.
    returns_view: bool,
    /// The function is declared `ref T f(...)` or `borrow T f(...)`: what it returns is a
    /// reference to the returned place, not the value in it.
    returns_ref: bool,
    /// The module-level variables. They live for the whole program.
    globals: HashSet<String>,
    /// The value of the expression checked next is not used by anything.
    discard: bool,
    /// For every loop around the current point: how deep its body is nested.
    loop_depths: Vec<usize>,
    /// The parts of variables that loans are on: each is the fields that lead to it.
    /// The first one is empty and stands for a whole variable.
    parts: Vec<Vec<String>>,
    /// The call that the `invoke` being checked starts as a task.
    invoke_call: Option<Span>,
    /// What the arguments of that call refer to.
    invoke_args: Vec<Loan>,
    /// The group the task of the last `invoke` went into.
    invoke_holder: Option<usize>,
    /// The places that tasks write their results to: the group, the variable, the
    /// part of it, and where the `invoke` is written.
    invoke_sites: HashSet<(usize, usize, u32, u32)>,
    /// The places that tasks show their live values in, in the same form.
    live_sites: HashSet<(usize, usize, u32, u32)>,
    /// What stands for the tasks that belong to the function being checked.
    fn_tasks: Option<usize>,
}

/// The names a pattern gives to parts of the value it matches.
fn pattern_names<'p>(pattern: &'p Pattern, out: &mut Vec<&'p String>) {
    match &pattern.kind {
        PatternKind::Binding(name) if name != "_" => out.push(name),
        PatternKind::Variant { parts, .. } => parts.iter().for_each(|part| pattern_names(part, out)),
        PatternKind::Outcome { inner: Some(inner), .. } => pattern_names(inner, out),
        _ => {}
    }
}

fn peel(expr: &Expr) -> &Expr {
    match &expr.kind {
        ExprKind::Mode { expr, .. } => peel(expr),
        _ => expr,
    }
}

/// The variable a place starts from: `a` in `a.b[0]`.
fn root_name(expr: &Expr) -> Option<&str> {
    match &expr.kind {
        ExprKind::SelfValue => Some("self"),
        ExprKind::Path(segments) if segments.len() == 1 => Some(&segments[0].name),
        ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } => root_name(recv),
        ExprKind::Index { recv, index } if !matches!(index.kind, ExprKind::Range { .. }) => root_name(recv),
        _ => None,
    }
}

fn is_whole_variable(expr: &Expr) -> bool {
    matches!(&expr.kind, ExprKind::SelfValue) || matches!(&expr.kind, ExprKind::Path(s) if s.len() == 1)
}

impl<'a> Checker<'a> {
    fn err(&mut self, msg: String, span: Span) {
        if self.reported.insert((span.start, msg.clone())) {
            self.diags.push(Diag::new(msg, span));
        }
    }

    // ----- types -----

    /// Whether a written type is a reference or contains one: a `ref`, a `borrow`,
    /// a slice, a `str`, or a type with such a field.
    fn syntax_view(&self, ty: &Type, seen: &mut HashSet<String>) -> bool {
        match &ty.kind {
            TypeKind::Ref { .. } | TypeKind::Borrow { .. } | TypeKind::Slice(_) | TypeKind::Prim(PrimTy::Str) | TypeKind::Function { .. } => true,
            TypeKind::Path(path) => {
                path.generics.iter().any(|g| self.syntax_view(g, seen)) || self.named_view(&path.segments[0], seen)
            }
            TypeKind::Failable(inner) | TypeKind::Heap(inner) | TypeKind::Array(inner, _) => self.syntax_view(inner, seen),
            TypeKind::Errorable(value, error) => {
                self.syntax_view(value, seen) || error.as_ref().is_some_and(|e| self.syntax_view(e, seen))
            }
            TypeKind::Tuple(items) => items.iter().any(|item| self.syntax_view(item, seen)),
            _ => false,
        }
    }

    /// Whether a `type` or `enum` has a field that is a reference.
    fn named_view(&self, name: &str, seen: &mut HashSet<String>) -> bool {
        if !seen.insert(name.to_string()) {
            return false;
        }
        if let Some(decl) = self.structs.get(name) {
            decl.fields.iter().any(|f| self.syntax_view(&f.ty, seen))
        } else if let Some(decl) = self.enums.get(name) {
            decl.variants.iter().flat_map(|v| &v.payload).any(|t| self.syntax_view(t, seen))
        } else {
            false
        }
    }

    fn ty_view(&self, ty: &Ty) -> bool {
        match ty {
            // A function value may be a closure, which refers to what it captures.
            Ty::Ref(_) | Ty::Borrow(_) | Ty::Slice(_) | Ty::Prim(PrimTy::Str) | Ty::Function(..) => true,
            Ty::Named(name, args) => args.iter().any(|a| self.ty_view(a)) || self.named_view(name, &mut HashSet::new()),
            Ty::Variant(name, _) => self.named_view(name, &mut HashSet::new()),
            Ty::Failable(inner) | Ty::Heap(inner) | Ty::Array(inner, _) => self.ty_view(inner),
            Ty::Errorable(value, error) => self.ty_view(value) || self.ty_view(error),
            Ty::Tuple(items) => items.iter().any(|item| self.ty_view(item)),
            _ => false,
        }
    }

    /// Whether the value of an expression is a reference or contains one.
    fn is_view(&self, expr: &Expr) -> bool {
        self.info.types.get(&expr.span).is_some_and(|ty| self.ty_view(ty))
    }

    /// The loans a value read from a place carries on. A value that is not a reference
    /// carries none: an `int` copied out of a list has nothing to do with the list.
    fn carried(&self, place: &Expr, loans: Vec<Loan>) -> Vec<Loan> {
        if self.is_view(place) { loans } else { Vec::new() }
    }

    /// Whether a place is reached through a raw pointer, which is not tracked.
    fn through_ptr(&self, expr: &Expr) -> bool {
        match &expr.kind {
            ExprKind::Unary { op: UnOp::Deref, .. } => true,
            ExprKind::Index { recv, .. } => {
                matches!(self.info.types.get(&recv.span).map(strip), Some(Ty::Ptr(_))) || self.through_ptr(recv)
            }
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } => self.through_ptr(recv),
            ExprKind::Mode { expr, .. } => self.through_ptr(expr),
            _ => false,
        }
    }

    // ----- variables -----

    fn lookup(&self, name: &str) -> Option<usize> {
        self.scopes.iter().rev().flat_map(|scope| scope.iter().rev()).copied().find(|id| self.vars[*id].name == name)
    }

    fn declare(&mut self, name: &str, state: State, kind: Kind, holds: Vec<Loan>) -> usize {
        let id = self.vars.len();
        self.vars.push(Var {
            name: name.to_string(),
            depth: self.scopes.len().saturating_sub(1),
            state,
            kind,
            from_caller: false,
            view: false,
            holds,
            dead: false,
            alive_until: 0,
            temp: false,
            env: false,
            counter: false,
            tasks: false,
        });
        if let Some(scope) = self.scopes.last_mut() {
            scope.push(id);
        }
        id
    }

    /// A stand-in for a value that is not stored in a variable. It is deeper than every
    /// block, so nothing that outlives the statement may refer to it.
    fn temp_var(&mut self) -> usize {
        let id = self.vars.len();
        self.vars.push(Var {
            name: "a temporary value".to_string(),
            depth: usize::MAX,
            state: State::Set,
            kind: Kind::Value,
            from_caller: false,
            view: false,
            holds: Vec::new(),
            dead: false,
            alive_until: 0,
            temp: true,
            env: false,
            counter: false,
            tasks: false,
        });
        id
    }

    /// A stand-in for the place where a closure keeps what it captures. That place
    /// belongs to the function, and is filled again each time a loop comes round: so
    /// the closure may not leave the function, nor the loop it is made in.
    fn env_var(&mut self) -> usize {
        let id = self.vars.len();
        self.vars.push(Var {
            name: "what the closure captures".to_string(),
            depth: self.loop_depths.last().copied().unwrap_or(0),
            state: State::Set,
            kind: Kind::Value,
            from_caller: false,
            view: false,
            holds: Vec::new(),
            dead: false,
            alive_until: 0,
            temp: false,
            env: true,
            counter: false,
            tasks: false,
        });
        id
    }

    /// How a variable is named in a message.
    fn shown(&self, id: usize) -> String {
        if self.vars[id].temp {
            "a temporary value".to_string()
        } else if self.vars[id].env {
            "what a closure captures".to_string()
        } else {
            format!("`{}`", self.vars[id].name)
        }
    }

    /// Reports a value that leaves a block or an arm while it still refers to a
    /// temporary made inside it.
    fn leaving(&mut self, loans: &[Loan], first_new: usize, span: Span) {
        if loans.iter().any(|loan| loan.on >= first_new && self.vars[loan.on].temp) {
            self.err(
                "this value refers to a temporary value, which is gone at the end of its statement: store it in a variable first".to_string(),
                span,
            );
        }
    }

    fn open_scope(&mut self) {
        self.scopes.push(Vec::new());
    }

    fn close_scope(&mut self) {
        for id in self.scopes.pop().unwrap_or_default() {
            self.vars[id].dead = true;
            self.vars[id].holds.clear();
        }
    }

    /// The part of its variable that a place is: the fields that lead to it. An element
    /// of an array or a list counts as the whole array or list.
    fn part_of(&mut self, place: &Expr) -> u32 {
        fn steps(place: &Expr, out: &mut Vec<String>) {
            match &place.kind {
                ExprKind::Field { recv, name } => {
                    steps(recv, out);
                    out.push(name.clone());
                }
                ExprKind::TupleField { recv, index } => {
                    steps(recv, out);
                    out.push(index.to_string());
                }
                ExprKind::Index { recv, .. } | ExprKind::Mode { expr: recv, .. } => steps(recv, out),
                _ => {}
            }
        }
        let mut path = Vec::new();
        steps(place, &mut path);
        match self.parts.iter().position(|known| *known == path) {
            Some(index) => index as u32,
            None => {
                self.parts.push(path);
                self.parts.len() as u32 - 1
            }
        }
    }

    /// Whether two parts of one variable have something in common: one is inside the
    /// other, or they are the same.
    fn overlap(&self, a: u32, b: u32) -> bool {
        let (a, b) = (&self.parts[a as usize], &self.parts[b as usize]);
        a.iter().zip(b).all(|(x, y)| x == y)
    }

    /// Whether the loans a variable holds still matter at `pos`: it is in scope and
    /// will be used again.
    fn alive(&self, id: usize, pos: u32) -> bool {
        let var = &self.vars[id];
        let last = self.last_use.get(&var.name).copied().unwrap_or(0).max(var.alive_until);
        !var.dead && pos <= last
    }

    /// Finds a variable that holds a loan on `on` which forbids the intended use.
    /// With `exclusive`, any loan is in the way; otherwise only a `borrow`.
    fn blocker(&self, on: usize, part: u32, exclusive: bool, pos: u32) -> Option<&str> {
        self.vars.iter().enumerate().find_map(|(holder, var)| {
            // A reference handed in by the caller holds a loan on itself: that marks
            // where it comes from, and is not a borrow of the variable.
            if holder == on || !self.alive(holder, pos) {
                return None;
            }
            var.holds.iter().any(|l| l.on == on && self.overlap(l.part, part) && (exclusive || l.mutable)).then_some(var.name.as_str())
        })
    }

    fn check_set(&mut self, id: usize, span: Span) {
        let name = self.vars[id].name.clone();
        let msg = match self.vars[id].state {
            State::Set => return,
            State::Unset => format!("`{name}` is used here, but it may not have a value yet"),
            State::Moved => format!("`{name}` was moved away and cannot be used any more"),
            State::MaybeMoved => format!("`{name}` may have been moved away before this point"),
        };
        self.err(msg, span);
        // Report each variable once.
        self.vars[id].state = State::Set;
    }

    /// Reads a part of a variable and returns the loans its value carries.
    fn read(&mut self, id: usize, part: u32, span: Span) -> Vec<Loan> {
        self.check_set(id, span);
        if let Some(holder) = self.blocker(id, part, false, span.start) {
            let name = &self.vars[id].name;
            let msg = match self.by_tasks(holder) {
                Some(why) => format!("`{name}` cannot be used here: {why}"),
                None => format!("`{name}` cannot be used here: `{holder}` has borrowed it for changing and is still in use"),
            };
            self.err(msg, span);
        }
        self.vars[id].holds.clone()
    }

    /// Checks that storing `loans` in `holder` does not let a reference outlive its value.
    fn store(&mut self, holder: usize, loans: &[Loan], span: Span) {
        for loan in loans {
            let target = &self.vars[loan.on];
            if target.depth > self.vars[holder].depth && !target.from_caller {
                let msg = if target.env {
                    format!(
                        "`{}` would keep a closure made inside this loop, but what the closure captures is replaced when the loop comes round again: use the closure inside the loop",
                        self.vars[holder].name
                    )
                } else if target.temp {
                    format!(
                        "`{}` would keep a reference to a temporary value, which is gone at the end of the statement",
                        self.vars[holder].name
                    )
                } else {
                    format!(
                        "`{}` would keep a reference to `{}`, but `{}` does not live as long",
                        self.vars[holder].name, target.name, target.name
                    )
                };
                self.err(msg, span);
            }
        }
    }

    // ----- flow -----

    fn snapshot(&self) -> Snapshot {
        self.vars.iter().map(|v| (v.state, v.holds.clone())).collect()
    }

    fn restore(&mut self, snapshot: &Snapshot) {
        for (var, (state, holds)) in self.vars.iter_mut().zip(snapshot) {
            var.state = *state;
            var.holds = holds.clone();
        }
    }

    /// Sets every variable to what is known when control arrives from any of `paths`.
    fn join(&mut self, paths: &[Snapshot]) {
        let Some(first) = paths.first() else { return };
        for i in 0..first.len().min(self.vars.len()) {
            let states: Vec<State> = paths.iter().filter_map(|p| p.get(i)).map(|(s, _)| *s).collect();
            let all = |s: State| states.iter().all(|x| *x == s);
            let any = |s: State| states.iter().any(|x| *x == s);
            self.vars[i].state = if all(State::Set) {
                State::Set
            } else if all(State::Moved) {
                State::Moved
            } else if any(State::Moved) || any(State::MaybeMoved) {
                State::MaybeMoved
            } else {
                State::Unset
            };
            let mut holds: Vec<Loan> = Vec::new();
            for path in paths {
                for loan in path.get(i).map(|(_, h)| h.as_slice()).unwrap_or_default() {
                    if !holds.contains(loan) {
                        holds.push(*loan);
                    }
                }
            }
            self.vars[i].holds = holds;
        }
    }

    // ----- functions -----

    fn function(&mut self, f: &FnDecl) {
        let Some(body) = &f.body else { return };
        self.vars.clear();
        self.scopes.clear();
        self.loops.clear();
        self.last_use.clear();
        self.fn_tasks = None;
        self.invoke_sites.clear();
        self.live_sites.clear();
        self.diverged = false;
        self.returns_ref = matches!(f.ret_mode, Mode::Ref | Mode::Borrow);
        self.returns_view = self.returns_ref || self.syntax_view(&f.ret, &mut HashSet::new());
        self.mentions_block(body, None);

        self.open_scope();
        if let Some(routine) = &f.routine {
            for live in &routine.lives {
                self.expr(&live.init);
            }
        }
        for param in &f.params {
            let (name, written_view) = match &param.kind {
                ParamKind::SelfParam => ("self", false),
                ParamKind::Named { ty, name } => (name.as_str(), self.syntax_view(ty, &mut HashSet::new())),
            };
            let kind = match param.mode {
                Mode::Ref => Kind::Shared,
                Mode::Borrow => Kind::Mut,
                // A view passed by value (a `str`, a slice) points at the caller's data too.
                _ if written_view => Kind::Shared,
                _ => Kind::Value,
            };
            let id = self.declare(name, State::Set, kind, Vec::new());
            if kind != Kind::Value {
                self.vars[id].from_caller = true;
                self.vars[id].holds = vec![Loan { on: id, mutable: kind == Kind::Mut, part: 0 }];
            }
        }
        // The live values of a routine are variables of it.
        if let Some(routine) = &f.routine {
            for live in &routine.lives {
                self.declare(&live.name, State::Set, Kind::Value, Vec::new());
            }
        }
        self.discard = true;
        self.block(body);
        self.close_scope();
    }

    /// Records the last mention of every variable. `loop_end` is the end of the
    /// outermost loop around the current position.
    fn mentions_block(&mut self, block: &Block, loop_end: Option<u32>) {
        for stmt in &block.stmts {
            match stmt {
                Stmt::Let(decl) => {
                    if let Some(init) = &decl.init {
                        self.mentions(init, loop_end);
                    }
                }
                Stmt::Expr(expr) => self.mentions(expr, loop_end),
            }
        }
    }

    fn mention(&mut self, name: &str, pos: u32, loop_end: Option<u32>) {
        let at = loop_end.unwrap_or(pos).max(pos);
        let entry = self.last_use.entry(name.to_string()).or_insert(0);
        *entry = (*entry).max(at);
    }

    fn mentions(&mut self, expr: &Expr, loop_end: Option<u32>) {
        let each = |c: &mut Self, items: &[Expr]| items.iter().for_each(|item| c.mentions(item, loop_end));
        match &expr.kind {
            ExprKind::Path(segments) if segments.len() == 1 => self.mention(&segments[0].name, expr.span.start, loop_end),
            ExprKind::SelfValue => self.mention("self", expr.span.start, loop_end),
            ExprKind::New { args, .. } | ExprKind::Tuple(args) | ExprKind::Array(args) => each(self, args),
            ExprKind::Repeat { value, .. } => self.mentions(value, loop_end),
            ExprKind::Init { fields, .. } => fields.iter().for_each(|f| self.mentions(&f.value, loop_end)),
            ExprKind::Call { callee, args } => {
                self.mentions(callee, loop_end);
                each(self, args);
            }
            ExprKind::MethodCall { recv, args, .. } => {
                self.mentions(recv, loop_end);
                each(self, args);
            }
            ExprKind::Field { recv: inner, .. }
            | ExprKind::TupleField { recv: inner, .. }
            | ExprKind::Try(inner)
            | ExprKind::Cast { expr: inner, .. }
            | ExprKind::Mode { expr: inner, .. }
            | ExprKind::Heap(inner)
            | ExprKind::Unary { expr: inner, .. } => self.mentions(inner, loop_end),
            ExprKind::Wait(inner) => self.mentions(inner, loop_end),
            ExprKind::Invoke { call, group, lives } => {
                each(self, lives);
                self.mentions(call, loop_end);
                if let Some(group) = group {
                    self.mentions(group, loop_end);
                }
            }
            ExprKind::Index { recv: a, index: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. }
            | ExprKind::Assign { target: a, value: b, .. }
            | ExprKind::Range { lo: a, hi: b } => {
                self.mentions(a, loop_end);
                self.mentions(b, loop_end);
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::ModeBlock { body: block, .. } => {
                self.mentions_block(block, loop_end)
            }
            ExprKind::If { cond, then, els } => {
                self.mentions(cond, loop_end);
                self.mentions_block(then, loop_end);
                if let Some(els) = els {
                    self.mentions(els, loop_end);
                }
            }
            ExprKind::While { cond, body } => {
                let end = loop_end.or(Some(expr.span.end));
                self.mentions(cond, end);
                self.mentions_block(body, end);
            }
            ExprKind::For { iter, body, .. } => {
                self.mentions(iter, loop_end);
                self.mentions_block(body, loop_end.or(Some(expr.span.end)));
            }
            ExprKind::Switch { subject, arms } => {
                self.mentions(subject, loop_end);
                for arm in arms {
                    if let PatternKind::Literal(literal) = &arm.pattern.kind {
                        self.mentions(literal, loop_end);
                    }
                    self.mentions(&arm.body, loop_end);
                }
            }
            ExprKind::Return(Some(value)) => self.mentions(value, loop_end),
            // Only what it captures; its body is a function of its own.
            ExprKind::Closure(closure) => each(self, &closure.captures),
            _ => {}
        }
    }

    // ----- statements -----

    /// Checks a block and returns the loans its value carries.
    fn block(&mut self, block: &Block) -> Vec<Loan> {
        self.open_scope();
        let first_new = self.vars.len();
        let mut loans = Vec::new();
        let discard = std::mem::replace(&mut self.discard, false);
        let count = block.stmts.len();
        for (i, stmt) in block.stmts.iter().enumerate() {
            if self.diverged {
                break;
            }
            loans = match stmt {
                Stmt::Let(decl) => {
                    let kind = match &decl.ty.kind {
                        TypeKind::Ref { .. } => Kind::Shared,
                        TypeKind::Borrow { .. } => Kind::Mut,
                        _ => Kind::Value,
                    };
                    let (state, holds) = match &decl.init {
                        Some(init) => (State::Set, self.expr(init)),
                        None => (State::Unset, Vec::new()),
                    };
                    let id = self.declare(&decl.name, state, kind, holds);
                    // `int n = invoke work();`: the task writes `n` when it is done.
                    if let Some(init) = &decl.init {
                        if self.info.invokes.get(&init.span) == Some(&InvokeKind::Place) {
                            self.result_into(id, 0, false, init.span.start, decl.span);
                        }
                    }
                    Vec::new()
                }
                // The last statement gives the block its value, if anything uses it.
                Stmt::Expr(expr) if i + 1 == count && !discard => self.tail(expr),
                Stmt::Expr(expr) => {
                    self.discard = true;
                    self.expr(expr)
                }
            };
        }
        // A value that leaves the block must not point at the block's own variables.
        self.leaving(&loans, first_new, block.span);
        let inner = self.scopes.last().cloned().unwrap_or_default();
        loans.retain(|loan| !inner.contains(&loan.on) && !self.vars[loan.on].temp);
        self.close_scope();
        loans
    }

    // ----- places -----

    /// Checks the index expressions inside a place, and anything a place hangs off
    /// that is not a variable.
    fn place_parts(&mut self, place: &Expr) {
        match &place.kind {
            ExprKind::Field { recv, .. } | ExprKind::TupleField { recv, .. } => self.place_parts(recv),
            ExprKind::Index { recv, index } => {
                self.expr(index);
                self.place_parts(recv);
            }
            ExprKind::Unary { op: UnOp::Deref, expr } => {
                self.expr(expr);
            }
            ExprKind::Path(_) | ExprKind::SelfValue => {}
            _ => {
                self.expr(place);
            }
        }
    }

    /// The variable a place belongs to, unless the place is behind a raw pointer.
    fn root(&self, place: &Expr) -> Option<usize> {
        if self.through_ptr(place) {
            return None;
        }
        root_name(place).and_then(|name| self.lookup(name))
    }

    /// What a reference to `place` points at.
    fn origin(&mut self, place: &Expr, span: Span) -> Vec<Loan> {
        self.place_parts(place);
        let Some(id) = self.root(place) else { return Vec::new() };
        let part = self.part_of(place);
        let holds = self.read(id, part, span);
        match self.vars[id].kind {
            // A reference to something reached through a reference points where that one does.
            Kind::Shared | Kind::Mut => self.narrowed(holds, id, part),
            Kind::Value => vec![Loan { on: id, mutable: false, part }],
        }
    }

    /// For a place reached through a reference: the loan that stands for what the
    /// reference points at is narrowed to the part that is used, so that `self.a` and
    /// `self.b` can be borrowed side by side.
    fn narrowed(&self, loans: Vec<Loan>, id: usize, part: u32) -> Vec<Loan> {
        loans.into_iter().map(|loan| if loan.on == id && loan.part == 0 { Loan { part, ..loan } } else { loan }).collect()
    }

    /// `mode place`: applies a passing mode and returns the loans the result carries.
    fn moded(&mut self, mode: Mode, place: &Expr, span: Span) -> Vec<Loan> {
        self.place_parts(place);
        let Some(id) = self.root(place) else {
            // A module-level variable is there for the whole program and for every
            // function: nothing may take its value away.
            if let Some(name) = root_name(place).filter(|name| self.globals.contains(*name) && self.lookup(name).is_none()) {
                if mode == Mode::Move && !self.info.copy_moves.contains(&span) {
                    self.err(format!("the module-level variable `{name}` cannot be moved: use `deep` or `ref`"), span);
                }
                return Vec::new();
            }
            // Something behind a raw pointer is not tracked.
            if root_name(place).is_some() || self.through_ptr(place) {
                return Vec::new();
            }
            // A reference to a value that is not stored in a variable.
            let mut loans = self.expr(place);
            if matches!(mode, Mode::Ref | Mode::Borrow) && !self.is_view(place) {
                let temp = self.temp_var();
                loans.push(Loan { on: temp, mutable: mode == Mode::Borrow, part: 0 });
            }
            return loans;
        };
        let name = self.vars[id].name.clone();
        let part = self.part_of(place);
        match mode {
            Mode::Copy => {
                let loans = self.read(id, part, span);
                self.carried(place, loans)
            }
            Mode::Deep => {
                self.read(id, part, span);
                Vec::new()
            }
            Mode::Ref => {
                let holds = self.read(id, part, span);
                match self.vars[id].kind {
                    Kind::Value => {
                        let mut loans = vec![Loan { on: id, mutable: false, part }];
                        loans.extend(holds);
                        loans
                    }
                    // A `ref` made from a `borrow` only reads.
                    _ => self.narrowed(holds, id, part).into_iter().map(|loan| Loan { mutable: false, ..loan }).collect(),
                }
            }
            Mode::Borrow => {
                self.check_set(id, span);
                if let Some(holder) = self.blocker(id, part, true, span.start) {
                    let msg = match self.by_tasks(holder) {
                        Some(why) => format!("`{name}` cannot be borrowed for changing: {why}"),
                        None => format!("`{name}` cannot be borrowed for changing: `{holder}` still refers to it"),
                    };
                    self.err(msg, span);
                }
                match self.vars[id].kind {
                    Kind::Value => {
                        let mut loans = vec![Loan { on: id, mutable: true, part }];
                        loans.extend(self.vars[id].holds.clone());
                        loans
                    }
                    _ => {
                        let holds = self.vars[id].holds.clone();
                        self.narrowed(holds, id, part)
                    }
                }
            }
            Mode::Move => {
                // A group stays where it was declared: its tasks may refer to what is
                // around it there.
                if matches!(self.info.types.get(&place.span).map(strip), Some(Ty::Named(group, _)) if group == "Group") {
                    self.err(format!("`{name}` is a group, and a group is never moved or handed back: pass it with `ref`"), span);
                }
                // Moving a value that can be copied is a copy: nothing is taken away.
                let copies = self.info.copy_moves.contains(&span);
                let holds = self.read(id, part, span);
                let holds = self.carried(place, holds);
                if !is_whole_variable(place) {
                    if !copies {
                        self.err(
                            format!("only a whole variable can be moved, not a part of `{name}`: use `deep`, `ref`, or move `{name}` itself"),
                            span,
                        );
                    }
                    return holds;
                }
                if self.vars[id].view {
                    if !copies {
                        self.err(
                            format!("`{name}` is only a view of a value that something else owns, so it cannot be moved: use `deep` or `ref`"),
                            span,
                        );
                    }
                    return holds;
                }
                if let Some(holder) = self.blocker(id, 0, true, span.start) {
                    let msg = match self.by_tasks(holder) {
                        Some(why) => format!("`{name}` cannot be moved: {why}"),
                        None => format!("`{name}` cannot be moved: `{holder}` still refers to it"),
                    };
                    self.err(msg, span);
                }
                // A `ref` is copied when it is passed on; everything else is gone afterwards.
                if self.vars[id].kind != Kind::Shared {
                    self.vars[id].state = State::Moved;
                }
                holds
            }
        }
    }

    /// The mode an expression is passed with: written out, or given by a `mode` block.
    fn mode_of<'e>(&self, expr: &'e Expr) -> Option<(Mode, &'e Expr)> {
        match &expr.kind {
            ExprKind::Mode { mode, expr: inner } => Some((*mode, inner)),
            _ => self.block_modes.get(&expr.span).map(|mode| (*mode, expr)),
        }
    }

    // ----- expressions -----

    /// Checks an expression and returns the loans its value carries.
    /// The value of a block, an arm or a `return`. A variable used as such a value is
    /// handed on: it is moved, unless its value can simply be copied.
    fn tail(&mut self, expr: &Expr) -> Vec<Loan> {
        let named = self.mode_of(expr).is_none() && root_name(expr).is_some() && !self.through_ptr(expr);
        if named && !self.info.copy_moves.contains(&expr.span) {
            return self.moded(Mode::Move, expr, expr.span);
        }
        self.expr(expr)
    }

    fn expr(&mut self, expr: &Expr) -> Vec<Loan> {
        // Whether the value of this expression is used. What it is made of always is.
        let discard = std::mem::replace(&mut self.discard, false);
        if let Some((mode, place)) = self.mode_of(expr) {
            return self.moded(mode, place, expr.span);
        }
        match &expr.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Str(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::Mode { .. } => Vec::new(),
            ExprKind::Path(_) | ExprKind::SelfValue | ExprKind::Field { .. } | ExprKind::TupleField { .. } => {
                self.place_parts(expr);
                match self.root(expr) {
                    Some(id) => {
                        let part = self.part_of(expr);
                        let loans = self.read(id, part, expr.span);
                        self.carried(expr, loans)
                    }
                    None => Vec::new(),
                }
            }
            ExprKind::Index { recv, index } => {
                if let ExprKind::Range { .. } = index.kind {
                    // A range makes a view of the indexed value.
                    self.expr(index);
                    return self.origin(recv, expr.span);
                }
                self.place_parts(expr);
                match self.root(expr) {
                    Some(id) => {
                        let part = self.part_of(expr);
                        let loans = self.read(id, part, expr.span);
                        self.carried(expr, loans)
                    }
                    None => Vec::new(),
                }
            }
            ExprKind::Call { callee, args } => {
                let held = self.callee(callee, args);
                let args: Vec<&Expr> = args.iter().collect();
                let mut loans = self.call(false, &args, expr);
                // What a closure hands back may point at what it captured.
                if self.is_view(expr) {
                    loans.extend(held);
                }
                loans
            }
            ExprKind::Format(_) | ExprKind::FieldLoop { .. } => Vec::new(),
            ExprKind::Repeat { value, .. } => self.call(false, &[value.as_ref()], expr),
            ExprKind::Closure(closure) => {
                let captures: Vec<&Expr> = closure.captures.iter().collect();
                let mut loans = self.call(false, &captures, expr);
                // A closure made with `heap` owns the place where its captures are kept.
                if !captures.is_empty() && !closure.owning {
                    let env = self.env_var();
                    loans.push(Loan { on: env, mutable: false, part: 0 });
                }
                self.closure_body(closure);
                loans
            }
            ExprKind::MethodCall { recv, args, .. } => {
                let mut all: Vec<&Expr> = vec![recv];
                all.extend(args.iter());
                self.call(true, &all, expr)
            }
            ExprKind::New { args, .. } | ExprKind::Tuple(args) | ExprKind::Array(args) => {
                let args: Vec<&Expr> = args.iter().collect();
                self.call(false, &args, expr)
            }
            ExprKind::Init { fields, .. } => {
                let args: Vec<&Expr> = fields.iter().map(|f| &f.value).collect();
                self.call(false, &args, expr)
            }
            ExprKind::Heap(inner) => self.call(false, &[inner.as_ref()], expr),
            ExprKind::Try(inner) => {
                // `x?` takes the value out of `x`, unless it can simply be copied.
                let takes = self.mode_of(inner).is_none()
                    && root_name(inner).is_some()
                    && !self.through_ptr(inner)
                    && !self.info.copy_moves.contains(&expr.span);
                if takes { self.moded(Mode::Move, inner, expr.span) } else { self.expr(inner) }
            }
            ExprKind::Cast { expr: inner, .. } => self.expr(inner),
            // What is read out of a `heap` value may refer to it: `*boxed` of a closure
            // is only good while `boxed` is.
            ExprKind::Unary { op: UnOp::Deref, expr: inner } if self.is_view(expr) && self.root(inner).is_some() => {
                let loans = self.origin(inner, expr.span);
                self.carried(expr, loans)
            }
            ExprKind::Unary { expr: inner, .. } => {
                self.expr(inner);
                Vec::new()
            }
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Range { lo: lhs, hi: rhs } => {
                self.expr(lhs);
                self.expr(rhs);
                Vec::new()
            }
            ExprKind::Assign { op, target, value } => {
                self.assign(op.is_some(), target, value, expr.span);
                Vec::new()
            }
            ExprKind::Block(block) | ExprKind::Unsafe(block) | ExprKind::ModeBlock { body: block, .. } => {
                self.discard = discard;
                self.block(block)
            }
            ExprKind::If { cond, then, els } => {
                self.expr(cond);
                let before = self.snapshot();
                let mut paths = Vec::new();
                self.discard = discard;
                let mut loans = self.block(then);
                if !self.diverged {
                    paths.push(self.snapshot());
                }
                self.diverged = false;
                self.restore(&before);
                if let Some(els) = els {
                    self.discard = discard;
                    loans.extend(self.expr(els));
                }
                if !self.diverged {
                    paths.push(self.snapshot());
                }
                self.diverged = paths.is_empty();
                self.join(&paths);
                loans
            }
            ExprKind::While { cond, body } => {
                self.repeat(|c| {
                    c.expr(cond);
                    c.discard = true;
                    c.block(body);
                });
                Vec::new()
            }
            ExprKind::For { mutable, var, iter, body, .. } => {
                let loans = self.expr(iter);
                let end = expr.span.end;
                let counter = !*mutable && matches!(iter.kind, ExprKind::Range { .. });
                self.repeat(|c| {
                    c.open_scope();
                    let id = c.declare(var, State::Set, Kind::Value, loans.clone());
                    c.vars[id].counter = counter;
                    // The collection stays borrowed for the whole loop. What a `next`
                    // method hands out belongs to the loop; anything else is a view.
                    c.vars[id].view = !loans.is_empty() && !c.info.iterations.contains(&iter.span);
                    c.vars[id].alive_until = end;
                    c.discard = true;
                    c.block(body);
                    c.close_scope();
                });
                Vec::new()
            }
            ExprKind::Switch { subject, arms } => self.switch(subject, arms, discard),
            ExprKind::Invoke { call, group, lives } => self.invoke(call, group.as_deref(), lives, expr),
            ExprKind::Wait(inner) => {
                if matches!(inner.kind, ExprKind::Invoke { .. }) {
                    return self.expr(inner);
                }
                let is_group = matches!(self.info.types.get(&inner.span).map(strip), Some(Ty::Named(name, _)) if name == "Group");
                if is_group {
                    self.expr(inner);
                    // The tasks are done: what they borrowed is free again.
                    if let Some(id) = self.root(peel(inner)) {
                        if !self.vars[id].from_caller {
                            self.vars[id].holds.clear();
                            self.vars[id].alive_until = 0;
                            self.live_sites.retain(|site| site.0 != id);
                        }
                    }
                    return Vec::new();
                }
                // The handle is used up.
                let loans = self.tail(inner);
                if self.is_view(expr) { loans } else { Vec::new() }
            }
            ExprKind::Return(value) => {
                if let Some(value) = value {
                    // Returning a place from a function that returns a reference refers to that place.
                    let loans = if self.returns_ref && self.mode_of(value).is_none() && root_name(value).is_some() {
                        self.origin(value, value.span)
                    } else if self.returns_ref {
                        self.expr(value)
                    } else {
                        self.tail(value)
                    };
                    // A reference to a value that only exists inside this `return`.
                    let is_reference = matches!(self.info.types.get(&value.span), Some(Ty::Ref(_) | Ty::Borrow(_)));
                    if self.returns_ref && self.mode_of(value).is_none() && root_name(value).is_none() && !is_reference {
                        self.err(
                            "this returns a reference to a temporary value, which is gone when the function returns".to_string(),
                            value.span,
                        );
                    }
                    if self.returns_view {
                        for loan in loans {
                            let target = &self.vars[loan.on];
                            if !target.from_caller {
                                let msg = format!(
                                    "this returns a reference to {}, which is gone when the function returns",
                                    self.shown(loan.on)
                                );
                                self.err(msg, value.span);
                            }
                        }
                    }
                }
                self.diverged = true;
                Vec::new()
            }
            ExprKind::Break | ExprKind::Continue => {
                let snapshot = self.snapshot();
                if let Some(ctx) = self.loops.last_mut() {
                    match expr.kind {
                        ExprKind::Break => ctx.breaks.push(snapshot),
                        _ => ctx.continues.push(snapshot),
                    }
                }
                self.diverged = true;
                Vec::new()
            }
        }
    }

    /// Checks a loop. The body is checked twice, the second time with what the first
    /// run left behind, so that a value moved in one round is missed in the next.
    fn repeat(&mut self, mut body: impl FnMut(&mut Self)) {
        let before = self.snapshot();
        let mut exits = vec![before.clone()];
        let mut entries = vec![before];
        self.loop_depths.push(self.scopes.len());
        for _ in 0..2 {
            self.join(&entries);
            self.diverged = false;
            self.loops.push(LoopCtx::default());
            body(self);
            let ctx = self.loops.pop().unwrap_or_default();
            if !self.diverged {
                let end = self.snapshot();
                entries.push(end.clone());
                exits.push(end);
            }
            entries.extend(ctx.continues.iter().cloned());
            exits.extend(ctx.continues);
            exits.extend(ctx.breaks);
        }
        self.loop_depths.pop();
        self.diverged = false;
        self.join(&exits);
    }

    /// The function of a call. Calling a function kept in a variable uses whatever that
    /// function captured: returns the loans it carries.
    fn callee(&mut self, callee: &Expr, args: &[Expr]) -> Vec<Loan> {
        let ExprKind::Path(segments) = &callee.kind else {
            return self.expr(callee);
        };
        let Some(id) = (segments.len() == 1).then(|| self.lookup(&segments[0].name)).flatten() else { return Vec::new() };
        let name = self.vars[id].name.clone();
        let held = self.read(id, 0, callee.span);
        let pos = callee.span.start;
        for loan in &held {
            if loan.on == id {
                continue;
            }
            let target = self.vars[loan.on].name.clone();
            // Something else that refers to a captured variable is in the way, just as
            // if the variable were used here directly.
            let other = self.vars.iter().enumerate().find_map(|(holder, var)| {
                let in_the_way = holder != id
                    && holder != loan.on
                    && self.alive(holder, pos)
                    && var.holds.iter().any(|l| l.on == loan.on && self.overlap(l.part, loan.part) && (loan.mutable || l.mutable));
                in_the_way.then(|| var.name.clone())
            });
            if let Some(other) = other {
                let what = if loan.mutable { "changes" } else { "reads" };
                self.err(format!("calling `{name}` {what} `{target}`, but `{other}` still refers to it"), callee.span);
            }
            // An argument that hands over the same variable.
            for arg in args {
                let Some((mode, place)) = self.mode_of(arg) else { continue };
                if self.root(place) != Some(loan.on) {
                    continue;
                }
                if mode == Mode::Borrow || (loan.mutable && mode == Mode::Ref) {
                    self.err(format!("`{target}` is passed to `{name}`, which has captured it already, and one of the two changes it"), arg.span);
                }
            }
        }
        held
    }

    /// Checks the body of a closure. It is a function of its own: what it captures
    /// comes in like a parameter passed with that mode.
    fn closure_body(&mut self, closure: &Closure) {
        let vars = std::mem::take(&mut self.vars);
        let scopes = std::mem::take(&mut self.scopes);
        let loops = std::mem::take(&mut self.loops);
        let loop_depths = std::mem::take(&mut self.loop_depths);
        let last_use = std::mem::take(&mut self.last_use);
        let fn_tasks = self.fn_tasks.take();
        let outer = (self.diverged, self.returns_view, self.returns_ref, self.discard);

        self.diverged = false;
        self.returns_ref = matches!(closure.ret_mode, Mode::Ref | Mode::Borrow);
        self.returns_view = self.returns_ref || self.syntax_view(&closure.ret, &mut HashSet::new());
        self.mentions_block(&closure.body, None);
        self.open_scope();
        let owned: Vec<&str> = closure.captures.iter().filter_map(capture_of).filter(|(mode, _)| *mode == Mode::Move).map(|(_, name)| name).collect();
        let mut incoming: Vec<(&str, Mode, bool)> = Vec::new();
        for capture in &closure.captures {
            if let Some((mode, name)) = capture_of(capture) {
                incoming.push((name, mode, self.is_view(capture)));
            }
        }
        for param in &closure.params {
            if let ParamKind::Named { ty, name } = &param.kind {
                incoming.push((name, param.mode, self.syntax_view(ty, &mut HashSet::new())));
            }
        }
        for (name, mode, is_view) in incoming {
            let kind = match mode {
                Mode::Ref => Kind::Shared,
                Mode::Borrow => Kind::Mut,
                _ if is_view => Kind::Shared,
                _ => Kind::Value,
            };
            let id = self.declare(name, State::Set, kind, Vec::new());
            if kind != Kind::Value {
                self.vars[id].from_caller = true;
                self.vars[id].holds = vec![Loan { on: id, mutable: kind == Kind::Mut, part: 0 }];
            }
            // What the closure took over stays in it: the body may run again.
            if mode == Mode::Move && owned.contains(&name) {
                self.vars[id].view = true;
            }
        }
        self.discard = true;
        self.block(&closure.body);
        self.close_scope();

        self.vars = vars;
        self.scopes = scopes;
        self.loops = loops;
        self.loop_depths = loop_depths;
        self.last_use = last_use;
        self.fn_tasks = fn_tasks;
        (self.diverged, self.returns_view, self.returns_ref, self.discard) = outer;
    }

    // ----- tasks -----

    /// If the variable named `holder` is a group with tasks: why what its tasks took
    /// cannot be used yet.
    fn by_tasks(&self, holder: &str) -> Option<String> {
        if !self.vars.iter().any(|var| var.tasks && !var.dead && var.name == holder) {
            return None;
        }
        Some(if holder == "the tasks of this function" {
            "a task of this function may still be using it. A task that is started without a group runs until the function returns".to_string()
        } else {
            format!("a task of `{holder}` may still be using it. It is free again after `wait {holder};`")
        })
    }

    /// What stands for the tasks that belong to the function being checked. They are
    /// waited for before the function returns, so they may refer to what lives that long.
    fn fn_tasks(&mut self) -> usize {
        if let Some(id) = self.fn_tasks {
            return id;
        }
        self.vars.push(Var {
            name: "the tasks of this function".to_string(),
            // They are waited for before the variables of the body are released.
            depth: 1,
            state: State::Set,
            kind: Kind::Value,
            from_caller: false,
            view: false,
            holds: Vec::new(),
            dead: false,
            alive_until: u32::MAX,
            temp: false,
            env: false,
            counter: false,
            tasks: true,
        });
        self.fn_tasks = Some(self.vars.len() - 1);
        self.vars.len() - 1
    }

    /// `invoke work(ref x) in tasks`: what the arguments refer to stays borrowed by
    /// the group until it is waited for.
    fn invoke(&mut self, call: &Expr, group: Option<&Expr>, lives: &[Expr], expr: &Expr) -> Vec<Loan> {
        let kind = self.info.invokes.get(&expr.span).copied().unwrap_or(InvokeKind::Discard);
        self.invoke_call = Some(call.span);
        self.invoke_args = Vec::new();
        self.expr(call);
        self.invoke_call = None;
        let mut args = std::mem::take(&mut self.invoke_args);
        // Where the live values are kept is handed to the task like a `ref`.
        let mut shown: Vec<(usize, u32, bool, Span)> = Vec::new();
        for live in lives {
            let place = peel(live);
            args.extend(self.moded(Mode::Ref, place, live.span));
            if let Some(id) = self.root(place) {
                shown.push((id, self.part_of(place), self.indexed_by_counter(place), live.span));
            }
        }
        self.invoke_holder = None;
        // `wait invoke ...`: the task is done before anything else happens.
        if kind == InvokeKind::Sync {
            return Vec::new();
        }
        let holder = match group {
            Some(group) => {
                self.expr(group);
                self.root(peel(group))
            }
            None => Some(self.fn_tasks()),
        };
        let Some(holder) = holder else { return Vec::new() };
        self.invoke_holder = Some(holder);
        // Every task shows its live value in a place of its own.
        for (id, part, by_counter, at) in shown {
            let key = (holder, id, part, expr.span.start);
            let taken = self.live_sites.iter().any(|site| site.0 == holder && site.1 == id && self.overlap(site.2, part));
            if taken && !(by_counter && self.live_sites.contains(&key)) {
                let msg = format!("two tasks would show their live value in `{}`: each task needs a `live` of its own", self.vars[id].name);
                self.err(msg, at);
            }
            self.live_sites.insert(key);
        }
        let keeper = self.vars[holder].name.clone();
        if self.vars[holder].from_caller {
            // The group came in from outside: nothing says how much longer than this
            // function it lives.
            if let Some(loan) = args.iter().find(|loan| loan.on != holder) {
                let msg = format!(
                    "a task that is put into `{keeper}` may run on after this function, so it cannot take a reference to {}: pass a value with `move`, `copy` or `deep`",
                    self.shown(loan.on)
                );
                self.err(msg, expr.span);
            }
        } else {
            self.store(holder, &args, expr.span);
            for loan in &args {
                if !self.vars[holder].holds.contains(loan) {
                    self.vars[holder].holds.push(*loan);
                }
            }
            self.vars[holder].alive_until = u32::MAX;
            self.vars[holder].tasks = true;
        }
        if kind == InvokeKind::Handle { args } else { Vec::new() }
    }

    /// Whether a place is an element whose index is the variable of a `for` loop over
    /// a range: then every round of the loop names another element.
    fn indexed_by_counter(&self, target: &Expr) -> bool {
        let ExprKind::Index { index, .. } = &target.kind else { return false };
        let ExprKind::Path(segments) = &index.kind else { return false };
        // Of the loop right around it: a loop further out names the same element in
        // every round of this one.
        segments.len() == 1
            && self.lookup(&segments[0].name).is_some_and(|id| self.vars[id].counter && self.loop_depths.last() == Some(&self.vars[id].depth))
    }

    /// The task that the last `invoke` started writes its result to a part of the
    /// variable `id` when it is done. Until the group is waited for, nothing else
    /// may use that place.
    fn result_into(&mut self, id: usize, part: u32, by_counter: bool, site: u32, span: Span) {
        let Some(holder) = self.invoke_holder else { return };
        let name = self.vars[id].name.clone();
        let keeper = self.vars[holder].name.clone();
        if self.vars[holder].from_caller {
            let msg = format!(
                "a task that is put into `{keeper}` may run on after this function, so its result cannot go to `{name}`: store the handle, or let the routine send its result"
            );
            self.err(msg, span);
            return;
        }
        let other = self.vars.iter().enumerate().find_map(|(other, var)| {
            let refers = var.holds.iter().any(|l| l.on == id && self.overlap(l.part, part));
            (other != id && other != holder && self.alive(other, span.start) && refers).then(|| var.name.clone())
        });
        if let Some(other) = other {
            self.err(format!("`{name}` cannot be changed here: `{other}` still refers to it"), span);
        }
        let reads = self.vars[holder].holds.iter().any(|l| l.on == id && !l.mutable && self.overlap(l.part, part));
        if reads {
            self.err(format!("the result of the task goes to `{name}`, which a task of `{keeper}` is still reading"), span);
        }
        let writes = self.vars[holder].holds.iter().any(|l| l.on == id && l.mutable && self.overlap(l.part, part));
        let key = (holder, id, part, site);
        if writes && !(by_counter && self.invoke_sites.contains(&key)) {
            self.err(format!("two tasks would write `{name}`: the result of each task needs a place of its own"), span);
        }
        self.invoke_sites.insert(key);
        let loan = Loan { on: id, mutable: true, part };
        self.store(holder, &[loan], span);
        if !self.vars[holder].holds.contains(&loan) {
            self.vars[holder].holds.push(loan);
        }
    }

    /// A call, or anything else that takes several values at once. The borrows of all
    /// arguments start together, once every argument has been computed.
    fn call(&mut self, has_receiver: bool, args: &[&Expr], expr: &Expr) -> Vec<Loan> {
        // The call an `invoke` starts as a task: what its arguments refer to is kept.
        let invoked = self.invoke_call == Some(expr.span);
        if invoked {
            self.invoke_call = None;
        }
        let mut groups: Vec<Vec<Loan>> = Vec::new();
        let result_is_view = self.is_view(expr);
        for arg in args {
            let mut loans = self.expr(arg);
            // A value made right here, of a type the result could point into: if the
            // result is a view, it may be a view of this temporary.
            let made_here = self.mode_of(arg).is_none() && root_name(arg).is_none() && !self.is_view(arg);
            let could_be_viewed = !matches!(self.info.types.get(&arg.span), Some(Ty::Prim(_) | Ty::IntLit | Ty::FloatLit) | None);
            if result_is_view && made_here && could_be_viewed {
                let temp = self.temp_var();
                loans.push(Loan { on: temp, mutable: false, part: 0 });
            }
            groups.push(loans);
        }
        if invoked {
            self.invoke_args = groups.iter().flatten().copied().collect();
        }

        for j in 0..groups.len() {
            for i in 0..j {
                let clash = groups[i].iter().find(|a| groups[j].iter().any(|b| a.on == b.on && self.overlap(a.part, b.part) && (a.mutable || b.mutable)));
                if let Some(loan) = clash {
                    let msg = format!(
                        "`{}` is used twice in one call, and one of the uses changes it",
                        self.vars[loan.on].name
                    );
                    self.err(msg, args[j].span);
                }
            }
        }

        // A reference handed to something that is changed and can hold references
        // (`(borrow views).push(ref x)`) may be kept by it.
        for (i, arg) in args.iter().enumerate() {
            let Some((Mode::Borrow, place)) = self.mode_of(arg) else { continue };
            let Some(holder) = self.root(place) else { continue };
            // What counts is the value being changed, not the reference to it: a `String`
            // behind a `borrow` still cannot hold a reference.
            let can_hold = self.info.types.get(&place.span).is_some_and(|ty| self.ty_view(strip(ty)));
            if !can_hold {
                continue;
            }
            let kept: Vec<Loan> = groups
                .iter()
                .enumerate()
                .filter(|(j, _)| *j != i)
                .flat_map(|(_, g)| g.iter().copied())
                .filter(|loan| loan.on != holder)
                .collect();
            self.store(holder, &kept, arg.span);
            for loan in kept {
                if !self.vars[holder].holds.contains(&loan) {
                    self.vars[holder].holds.push(loan);
                }
            }
        }

        if !self.is_view(expr) {
            return Vec::new();
        }
        // A method's result refers to its receiver; a function's result may refer to
        // any of its arguments.
        if has_receiver { groups.into_iter().next().unwrap_or_default() } else { groups.into_iter().flatten().collect() }
    }

    fn assign(&mut self, compound: bool, target: &Expr, value: &Expr, span: Span) {
        // `total = invoke work();`: the task writes `total` when it is done.
        if !compound && self.info.invokes.get(&value.span) == Some(&InvokeKind::Place) {
            self.expr(value);
            let target = peel(target);
            self.place_parts(target);
            if let Some(id) = self.root(target) {
                let part = self.part_of(target);
                let by_counter = self.indexed_by_counter(target);
                self.result_into(id, part, by_counter, value.span.start, target.span);
                // An array that was declared without a value is filled by its tasks.
                if (is_whole_variable(target) && self.vars[id].kind != Kind::Mut) || self.vars[id].state == State::Unset {
                    self.vars[id].state = State::Set;
                }
            }
            return;
        }
        let loans = self.expr(value);
        // Assigning to a copy changes nothing.
        if let ExprKind::Mode { mode: Mode::Copy | Mode::Deep, .. } = &target.kind {
            return;
        }
        let target = peel(target);
        self.place_parts(target);
        let Some(id) = self.root(target) else { return };
        let name = self.vars[id].name.clone();

        // Writing through a `borrow` changes the value it points at, not the variable.
        let rebinds = is_whole_variable(target) && !compound && self.vars[id].kind != Kind::Mut;
        if !rebinds {
            self.check_set(id, span);
        }
        let part = self.part_of(target);
        if let Some(holder) = self.blocker(id, part, true, span.start) {
            let msg = match self.by_tasks(holder) {
                Some(why) => format!("`{name}` cannot be changed here: {why}"),
                None => format!("`{name}` cannot be changed here: `{holder}` still refers to it"),
            };
            self.err(msg, target.span);
        }
        self.store(id, &loans, span);
        if rebinds {
            self.vars[id].state = State::Set;
            self.vars[id].holds = loans;
        } else {
            for loan in loans {
                if !self.vars[id].holds.contains(&loan) {
                    self.vars[id].holds.push(loan);
                }
            }
        }
    }

    fn switch(&mut self, subject: &Expr, arms: &[Arm], discard: bool) -> Vec<Loan> {
        // The names in an arm are views into the value being switched over; under
        // `switch by borrow` what they name can be changed through them. Where the
        // value is handed over to the `switch by`, the names own what they name.
        let naming = self.info.switches.get(&subject.span).copied().unwrap_or_default();
        let place = peel(subject);
        let views = if naming != Naming::Own && root_name(place).is_some() && !self.through_ptr(place) {
            let loans = self.expr(subject);
            match self.root(place) {
                Some(id) if self.vars[id].kind == Kind::Value => {
                    let part = self.part_of(place);
                    let mut all = vec![Loan { on: id, mutable: naming == Naming::Change, part }];
                    all.extend(loans);
                    all
                }
                _ => loans,
            }
        } else {
            self.expr(subject)
        };

        let before = self.snapshot();
        let mut paths = Vec::new();
        let mut loans = Vec::new();
        for arm in arms {
            self.restore(&before);
            self.diverged = false;
            self.open_scope();
            let mut names = Vec::new();
            pattern_names(&arm.pattern, &mut names);
            for name in names {
                let kind = match naming {
                    Naming::View => Kind::Shared,
                    Naming::Change => Kind::Mut,
                    Naming::Own => Kind::Value,
                };
                let id = self.declare(name, State::Set, kind, views.clone());
                self.vars[id].view = naming != Naming::Own;
            }
            let first_new = self.vars.len();
            self.discard = discard;
            let mut arm_loans = if discard { self.expr(&arm.body) } else { self.tail(&arm.body) };
            self.leaving(&arm_loans, first_new, arm.body.span);
            let inner = self.scopes.last().cloned().unwrap_or_default();
            arm_loans.retain(|loan| !inner.contains(&loan.on) && !(loan.on >= first_new && self.vars[loan.on].temp));
            loans.extend(arm_loans);
            self.close_scope();
            if !self.diverged {
                paths.push(self.snapshot());
            }
        }
        self.diverged = !arms.is_empty() && paths.is_empty();
        self.join(&paths);
        loans
    }
}
