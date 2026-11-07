# hermes_xtensa_syscall(number, a0, a1, a2, a3) -> result: the number in a2 and the arguments in a3 to a6,
# where the call0 ABI has put them already, and the result in a2. The kernel keeps every other register.
# User code calls this, so it's its own library, which a loaded module gets a copy of too.
    .section .text.hermes_xtensa_syscall, "ax"
    .balign 4
    .global hermes_xtensa_syscall
hermes_xtensa_syscall:
    syscall
    ret
