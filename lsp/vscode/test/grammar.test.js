// Runs the TextMate grammar over hkl source with the same engine VS Code uses and
// checks the scopes it gives. `npm test` in lsp/vscode.

const assert = require('assert');
const fs = require('fs');
const path = require('path');
const oniguruma = require('vscode-oniguruma');
const textmate = require('vscode-textmate');

const SOURCE = `// a comment with "no string" in it
/* block
   comment */
type Vec2 {
    float32 x;
}

enum Shape {
    float32 Circle,
    Empty,
}

extend Shape with HasArea {
    public float32 area(ref self) {
        return switch by self {
            Shape::Circle r => { 3.14 * r * r; }
            default => 0x1F,
        };
    }
}

import geometry::shapes;

int! main() {
    int first = pair.0.1 + heap_value;
    function<int(copy int)> chosen = shapes::double_area;
    geometry::shapes::Rect room = pick::<int>(1);
    Maybe<int> found = Maybe<int>::Just(1);
    mut List<int> items = new List<int>();
    str text = "tab\\there \\q";
    char c = '\\n';
    if count >= 10 && true { println(text); }
    point.x = max::<int>(1_000, 2e3)?;
    for (int i in 0..n) { continue; }
    return none;
}

public namespace geo {
    int inside() { return 1; }
    private int hidden() { return 2; }
}
`;

async function main() {
    const wasm = fs.readFileSync(require.resolve('vscode-oniguruma/release/onig.wasm'));
    await oniguruma.loadWASM(wasm.buffer.slice(wasm.byteOffset, wasm.byteOffset + wasm.byteLength));
    const registry = new textmate.Registry({
        onigLib: Promise.resolve({
            createOnigScanner: (patterns) => new oniguruma.OnigScanner(patterns),
            createOnigString: (text) => new oniguruma.OnigString(text),
        }),
        loadGrammar: async () => {
            const file = path.join(__dirname, '..', 'syntaxes', 'hkl.tmLanguage.json');
            return textmate.parseRawGrammar(fs.readFileSync(file, 'utf8'), file);
        },
    });
    const grammar = await registry.loadGrammar('source.hkl');

    // Every token of the source: its text and its innermost scope.
    const tokens = [];
    let state = textmate.INITIAL;
    for (const line of SOURCE.split('\n')) {
        const result = grammar.tokenizeLine(line, state);
        state = result.ruleStack;
        for (const token of result.tokens) {
            const text = line.slice(token.startIndex, token.endIndex);
            if (text.trim()) {
                tokens.push({ text, scopes: token.scopes, scope: token.scopes[token.scopes.length - 1] });
            }
        }
    }

    let checks = 0;
    /** The `nth` token with this text has this scope. */
    const expect = (text, scope, nth = 0) => {
        const found = tokens.filter((token) => token.text === text)[nth];
        assert.ok(found, `no token \`${text}\` (#${nth})`);
        assert.strictEqual(found.scope, scope, `scope of \`${text}\` (#${nth})`);
        checks += 1;
    };

    // The `//` marker is a token of its own; a quote inside a comment starts no string.
    expect(' a comment with "no string" in it', 'comment.line.double-slash.hkl');
    for (const part of ['block', 'comment']) {
        const inside = tokens.find((token) => token.text.trim() === part);
        assert.ok(inside && inside.scopes.includes('comment.block.hkl'), `\`${part}\` is inside the block comment`);
    }
    expect('type', 'storage.type.hkl');
    expect('Vec2', 'entity.name.type.hkl');
    expect('float32', 'support.type.primitive.hkl');
    expect('x', 'variable.other.hkl');
    expect('enum', 'storage.type.hkl');
    expect('Circle', 'entity.name.type.hkl', 0); // The declaration: a variant is a type.
    expect('Circle', 'variable.other.enummember.hkl', 1); // `Shape::Circle`
    expect('extend', 'storage.type.hkl');
    expect('with', 'storage.type.hkl');
    expect('public', 'storage.modifier.hkl');
    expect('area', 'entity.name.function.hkl');
    expect('ref', 'storage.modifier.hkl');
    expect('self', 'variable.language.self.hkl');
    expect('return', 'keyword.control.hkl');
    expect('switch', 'keyword.control.hkl');
    expect('by', 'keyword.control.hkl');
    expect('=>', 'keyword.operator.arrow.hkl');
    expect('3.14', 'constant.numeric.float.hkl');
    expect('default', 'keyword.control.hkl');
    expect('0x1F', 'constant.numeric.hex.hkl');
    expect('import', 'storage.type.hkl');
    expect('geometry', 'entity.name.namespace.hkl');
    expect('shapes', 'entity.name.namespace.hkl');
    // `pair.0.1` reads two parts of a tuple; it is not the number 0.1.
    expect('0', 'constant.numeric.integer.hkl', 0);
    expect('1', 'constant.numeric.integer.hkl', 0);
    expect('heap_value', 'variable.other.hkl');
    expect('function', 'support.type.hkl');
    // A module in front of a name; `pick::<int>` is a call with generic arguments.
    expect('shapes', 'entity.name.namespace.hkl', 1);
    expect('double_area', 'variable.other.hkl');
    expect('geometry', 'entity.name.namespace.hkl', 1);
    expect('shapes', 'entity.name.namespace.hkl', 2);
    expect('Rect', 'entity.name.type.hkl');
    expect('pick', 'entity.name.function.hkl');
    expect('Maybe', 'entity.name.type.hkl', 1);
    expect('Just', 'variable.other.enummember.hkl');
    expect('Shape', 'entity.name.type.hkl', 2); // In `Shape::Circle`.
    expect('int', 'support.type.primitive.hkl');
    expect('!', 'keyword.operator.logical.hkl');
    expect('main', 'entity.name.function.hkl');
    expect('mut', 'storage.modifier.hkl');
    expect('List', 'entity.name.type.hkl');
    expect('new', 'storage.type.hkl');
    expect('str', 'support.type.primitive.hkl');
    expect('\\t', 'constant.character.escape.hkl');
    expect('\\q', 'invalid.illegal.unknown-escape.hkl');
    expect("'\\n'", 'string.quoted.single.hkl');
    expect('if', 'keyword.control.hkl');
    expect('namespace', 'storage.type.hkl');
    expect('geo', 'entity.name.namespace.hkl');
    expect('private', 'storage.modifier.hkl');
    expect('hidden', 'entity.name.function.hkl');
    expect('>=', 'keyword.operator.comparison.hkl');
    expect('&&', 'keyword.operator.logical.hkl');
    expect('true', 'constant.language.hkl');
    expect('println', 'entity.name.function.hkl');
    expect('x', 'variable.other.property.hkl', 1); // `point.x`
    expect('max', 'entity.name.function.hkl');
    expect('1_000', 'constant.numeric.integer.hkl');
    expect('2e3', 'constant.numeric.float.hkl');
    expect('?', 'keyword.operator.try.hkl');
    expect('for', 'keyword.control.hkl');
    expect('in', 'keyword.control.hkl');
    expect('0', 'constant.numeric.integer.hkl');
    expect('..', 'keyword.operator.range.hkl');
    expect('n', 'variable.other.hkl');
    expect('continue', 'keyword.control.hkl');
    expect('none', 'constant.language.hkl');

    // A string never runs past its line, and code after one is code again.
    const text = tokens.find((token) => token.text === 'tab');
    assert.ok(text.scopes.includes('string.quoted.double.hkl'));
    const after = grammar.tokenizeLine('str s = "never closed', textmate.INITIAL);
    const next = grammar.tokenizeLine('int a = 1;', after.ruleStack);
    assert.deepStrictEqual(next.tokens[0].scopes, ['source.hkl', 'support.type.primitive.hkl']);

    // The examples of the compiler tokenize without any text left unrecognised as a name.
    const examples = path.join(__dirname, '..', '..', '..', 'examples');
    for (const file of fs.readdirSync(examples).filter((name) => name.endsWith('.hkl'))) {
        let stack = textmate.INITIAL;
        for (const line of fs.readFileSync(path.join(examples, file), 'utf8').split(/\r?\n/)) {
            const result = grammar.tokenizeLine(line, stack);
            stack = result.ruleStack;
            for (const token of result.tokens) {
                const word = line.slice(token.startIndex, token.endIndex);
                if (/^[A-Za-z_]\w*$/.test(word)) {
                    assert.ok(token.scopes.length > 1, `${file}: \`${word}\` has no scope`);
                }
            }
        }
        assert.strictEqual(stack.depth, 1, `${file}: a string or comment is left open at the end`);
    }

    console.log(`grammar: ${checks + 4} checks passed`);
}

main().catch((error) => {
    console.error(error);
    process.exit(1);
});
