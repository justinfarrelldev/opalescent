# Plans

Plans live in the `plans` folder on the top-level of the project. Follow plans exactly. While implementing a feature, create a checklist in the checklists folder (in `plans`) that is full of checklist bullet points that are kept UP-TO-DATE with the implementation status.

## Methodology

Always use test-driven development with red-green-refactor. Never, ever skip any phases of red-green-refactor. When implementing new language features, make new test-projects to ensure the features work (with minimal scopes for each).

## Test isolation

Never ship test-only flags, environment switches, fake backends or fault injection that users can activate during the normal Opalescent lifecycle. This includes debug builds, builds with all features enabled, generated programs and reloads. Disabling a switch by default or clearing it in a launcher is not isolation. Keep controls in dedicated test harnesses or separately linked test artifacts only. Verify that ordinary builds cannot activate them and that the isolated tests still exercise the intended behavior.

## Language Goals

Read the full STDLIB.md file, README.md, language-spec and OPALESCENT_CRASH_COURSE.md files in their entirety before starting work.

## Commits

Use atomic commits. You are not allowed to modify or skip the pre-commit hook.

## Reviews

After all planned work has been implemented, a subagent must do a thorough code review of the work you have done to ensure it fully implements what was specified in a maintainable, safe manner. This is not a toy project - spare no expense on maintainability and readability over the long-term. This includes with code written in Opalescent.

## On Match Statements

Match statements will not be coming to Opalescent for the time being. Please keep this in mind when drafting proposals.

## Absolutely No Brackets

No brackets around if-statements, no brackets around function bodies, no brackets around loops or guards....

Correct:

```opal
entry main = f() => 
    print('Hello, world!')
```

Incorrect:

```opal
entry main = f() => {
    print('Hello, world!')
}
```

Correct:

```opal
if num1 is 0:
    print('Number is 0')
```

Incorrect:

```
if num1 is 0 {
    print('Number is 0')
}
```

## Commands

Prefer your built-in searching commands for actions like finding files. Do not use grep, sed or ripgrep for these actions (or any other grepping-utility for finding files) when they could be done with your internal tools relatively easily. The same goes with using cat for reading files. Additionally, do not pipe long chains of commands together - make sure your command outputs are simple and make sense at a glance. Where there is ambiguity, state what you will do out-loud before doing them - for example "Now I will use xyz to do abc"
