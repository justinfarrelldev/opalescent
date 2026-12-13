import type { OpalescentCompletionItem, OpalescentStaticHoverInfo } from './completion.js';

const templates: [string, string, string][] = [
  ['scenario', 'scenario ${1:behavior}:\n\tit should ${2:work}:\n\t\tf(): void =>\n\t\t\t$0\n\t\t\treturn void', 'Groups related cases. Nested scenarios inherit metadata and hooks.'],
  ['it should', 'it should ${1:behavior}:\n\tf(): void =>\n\t\t$0\n\t\treturn void', 'Defines a case with one void callback. Quote titles containing a colon.'],
  ['unit under test', 'unit under test: ${1:function_name}', 'Associate a function with a case for selection and reporting, without calling it.'],
  ['units under test', 'units under test: ${1:first}, ${2:second}', 'Associate multiple functions with the case.'],
  ['kind', 'kind: ${1|unit,integration,end_to_end|}', 'Select the case category. End-to-end tests also build the application.'],
  ['requires exclusive access to', "requires exclusive access to: '${1:resource}'", 'Serialize attempts sharing this key within the current runner invocation.'],
  ['world', 'world ${1:Fixture}:\n\tsetup: f(): ${2:int64} =>\n\t\treturn ${3:0}', 'Defines per-attempt state. Test callbacks borrow the World and access `.state`.'],
  ['worlds', 'worlds: ${1:Fixture}', 'Inject Worlds in order, or use `none` to clear subscriptions. In a World, lists dependencies.'],
  ['activate worlds', 'activate worlds: ${1:Fixture}', 'Run World setup and cleanup without injecting a body parameter.'],
  ['setup', 'setup: f(): ${1:int64} =>\n\treturn ${2:0}', 'Returns the initial World state for this attempt.'],
  ['cleanup', 'cleanup: f(mutable ref state: ${1:int64}): void =>\n\t$0\n\treturn void', 'Releases resources after successful setup. Receives the state, not the World.'],
  ['before each test', 'before each test:\n\tf(): void =>\n\t\t$0\n\t\treturn void', 'Runs after World setup, from outer scopes to inner scopes.'],
  ['after each test', 'after each test:\n\tf(): void =>\n\t\t$0\n\t\treturn void', 'Runs before World cleanup, from inner scopes to outer scopes.'],
  ['examples of', 'examples of ${1:Example}:\n\texample ${2:title}:\n\t\t${3:field}: ${4:value}', 'Run the body separately for each named record. Add a read-only `ref` parameter for the record.'],
  ['example', 'example ${1:title}:\n\t${2:field}: ${3:value}', 'Defines one independently selectable example row.'],
  ['expect', 'expect ${1:actual} to be ${2:expected}', 'Assert a typed value. A mismatch fails the attempt, not an application error.'],
  ['expect eventually', 'expect eventually ${1:observation} to be ${2:expected} within ${3:1} seconds', 'Retry an observation until it matches or the deadline expires. Expected values are captured once.'],
  ['to be', 'to be ${1:expected}', 'Compare supported values for typed equality.'],
  ['not to be', 'not to be ${1:expected}', 'Assert that two values differ.'],
  ['to be greater than', 'to be greater than ${1:number}', 'Compare numbers using strict greater-than ordering.'],
  ['to be less than', 'to be less than ${1:number}', 'Compare numbers using strict less-than ordering.'],
  ['to be at least', 'to be at least ${1:number}', 'Assert an inclusive lower bound.'],
  ['to be at most', 'to be at most ${1:number}', 'Assert an inclusive upper bound.'],
  ['to be empty', 'to be empty$0', 'Require an empty string or array.'],
  ['not to be empty', 'not to be empty$0', 'Require a nonempty string or array.'],
  ['to contain', 'to contain ${1:text}', 'Require a substring.'],
  ['not to contain', 'not to contain ${1:text}', 'Reject a substring.'],
  ['to start with', 'to start with ${1:text}', 'Check the string prefix.'],
  ['to end with', 'to end with ${1:text}', 'Check the string suffix.'],
  ['not to end with', 'not to end with ${1:text}', 'Reject a string suffix.'],
  ['to contain exactly', 'to contain exactly ${1:items} in order', 'Compare array contents in order, including repeated values.'],
  ['to be the variant', 'to be the ${1:Variant} variant of ${2:Type}', 'Check a nominal variant without comparing its payload.'],
  ['to have been called once', 'to have been called once$0', 'Require exactly one call to this double.'],
  ['to have been called exactly', 'to have been called exactly ${1:2} times', 'Check the call count on a double.'],
  ['to have never been called', 'to have never been called$0', 'Require no calls to this double.'],
  ['to have been called with', 'to have been called with (${1:args})', 'Require a call with matching arguments.'],
  ['expect called', 'expect ${1:writer} to have been called ${2:once}', 'Check call counts or argument history on an active double.'],
  ['double', 'double ${1:Write} replaces ${2:operation} from ${3:../src/io}\n\tas used by ${4:../src/app}', 'Declares a typed replacement for one import edge. Construct a handle with `new`.'],
  ['stub', 'stub ${1:writer}(${2:arguments}) returns ${3:value}', 'Configure an exact return rule for a double.'],
  ['stub failure', 'stub ${1:writer}(${2:arguments}) fails with ${3:ErrorType.Variant}', 'Configure a declared application error for matching arguments.'],
  ['stub using', 'stub ${1:writer} using ${2:replacement}', 'Use a checked named function as the fallback.'],
  ['stub otherwise', 'stub ${1:writer}:\n\totherwise fail the test', 'Fail the attempt on an unmatched call.'],
  ['spy', 'spy ${1:writer} using original', 'Track calls and forward unmatched arguments to the original function.'],
  ['verify', 'verify ${1:writer}', 'Check that all exact rules were exercised.'],
  ['restore', 'restore ${1:writer}', 'Disable interception of this import edge.']
];

export const testSnippets: OpalescentCompletionItem[] = templates.map(([name, insertText, documentation]) => ({
  detail: `Native test: ${name}`, documentation, insertText, isSnippet: true, kind: 'snippet', name
}));

const helpers: [string, string, string][] = [
  ['TemporaryDirectory', '', 'A private temporary directory. Remove it explicitly during cleanup.'],
  ['ApplicationExecutable', '', 'Opaque descriptor of the normal application executable.'],
  ['TerminalProcess', '', 'A terminal child process. Stop it explicitly during cleanup.'],
  ['attach_text', '(mutable ref context: TestContext, name: string, text: string): void', 'Attach diagnostic text to the current attempt report.'],
  ['temporary_directory_create', '(): TemporaryDirectory errors CreateFailureError, AllocationFailureError', 'Create a unique private directory.'],
  ['temporary_directory_file', '(ref directory: TemporaryDirectory, name: string): string', 'Build a filename in the temporary directory.'],
  ['temporary_directory_remove', '(mutable ref directory: TemporaryDirectory): void errors DeleteFailureError, PermissionDeniedError, InvalidPathError, DirectoryNotFoundError, IsNotADirectoryError, DirectoryNotEmptyError', 'Explicitly remove a temporary directory.'],
  ['application_executable', '(): ApplicationExecutable', 'Get the application built for an end-to-end test.'],
  ['terminal_process_launch', '(executable: ApplicationExecutable, argument: string, directory: string, columns: int64, rows: int64): TerminalProcess errors CreateFailureError, AllocationFailureError', 'Launch the application in a pseudo-terminal.'],
  ['terminal_process_send_text', '(mutable ref process: TerminalProcess, text: string): void errors WriteFailureError', 'Send text to the child once.'],
  ['terminal_process_send_key', '(mutable ref process: TerminalProcess, name: string): void errors WriteFailureError', 'Send a named key to the child.'],
  ['terminal_process_row', '(ref process: TerminalProcess, row: int64): string', 'Read a zero-based terminal row.'],
  ['terminal_process_cursor_line', '(ref process: TerminalProcess): int64', 'Observe the cursor line.'],
  ['terminal_process_cursor_column', '(ref process: TerminalProcess): int64', 'Observe the cursor column.'],
  ['terminal_process_exited', '(ref process: TerminalProcess): boolean', 'Check whether the child has exited.'],
  ['terminal_process_exit_code', '(ref process: TerminalProcess): int64', 'Observe the child exit code.'],
  ['terminal_process_transcript', '(ref process: TerminalProcess): string', 'Read captured terminal text and control sequences.'],
  ['terminal_process_stop', '(mutable ref process: TerminalProcess): void errors DeleteFailureError', 'Stop and reap the child process.']
];

export const testHelpers = helpers.map(([name, signature, documentation]) => ({
  detail: name + signature, documentation, moduleName: 'standard.testing', name, typeOnly: !signature
}));

export const testBuiltins: OpalescentStaticHoverInfo[] = [
  { detail: 'TestContext', documentation: 'Optional final `mutable ref` parameter for bodies and hooks. Provides `failed`, `case_id` and `attempt`.', name: 'TestContext' },
  { detail: 'errors inferred', documentation: 'Infer the application errors escaping a managed test callback.', name: 'inferred' }
];

export const testHovers = new Map<string, OpalescentStaticHoverInfo>();
for (const [name, , documentation] of templates) {
  for (const word of name.split(' ')) {
    if (!testHovers.has(word) && !['at', 'been', 'each', 'failure', 'have', 'not', 'of', 'test', 'than', 'the', 'to', 'under', 'using', 'with'].includes(word)) {
      testHovers.set(word, { detail: name, documentation, name: word });
    }
  }
}
for (const [keyword, related] of Object.entries({ fails: 'stub failure', original: 'spy', replaces: 'double', returns: 'stub', seconds: 'expect eventually', within: 'expect eventually' })) {
  const template = templates.find(([name]) => name === related);
  if (template) {
    testHovers.set(keyword, { detail: related, documentation: template[2], name: keyword });
  }
}
for (const item of [...testBuiltins, ...testHelpers]) {
  testHovers.set(item.name, item);
}
