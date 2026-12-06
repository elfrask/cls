//! Programas compartidos por las suites F2 (objetos) y F3 (ejecución).
//!
//! `exit_unix` es el código observado en Unix: el SO trunca a 8 bits
//! (`1024` -> `0`). En Windows el exit code es de 32 bits.

#![allow(dead_code)]

pub struct Program {
    pub name: &'static str,
    pub source: &'static str,
    pub exit_windows: i64,
    pub exit_unix: i64,
    pub stdout: &'static str,
}

pub const PROGRAMS: &[Program] = &[
    Program {
        name: "return_42",
        source: "function main(args: String[]) -> int { return 42; };",
        exit_windows: 42,
        exit_unix: 42,
        stdout: "",
    },
    Program {
        name: "arithmetic",
        source: "function main(args: String[]) -> int {
            var a = 2; var b = 3; var c = 4;
            return a + b * c - 8;
        };",
        exit_windows: 6,
        exit_unix: 6,
        stdout: "",
    },
    Program {
        name: "division_remainder",
        source: "function main(args: String[]) -> int {
            var a = 100; var b = 7;
            return a / b + a % b;
        };",
        exit_windows: 16,
        exit_unix: 16,
        stdout: "",
    },
    Program {
        name: "parentheses",
        source: "function main(args: String[]) -> int { return ((2 + 3) * (4 - 1)) / 3; };",
        exit_windows: 5,
        exit_unix: 5,
        stdout: "",
    },
    Program {
        name: "unary_neg",
        source: "function main(args: String[]) -> int { var x = 5; return -x + 8; };",
        exit_windows: 3,
        exit_unix: 3,
        stdout: "",
    },
    Program {
        name: "bitwise",
        source: "function main(args: String[]) -> int {
            var x = 10;
            return (x & 6) | (x ^ 3) + (~1 & 7);
        };",
        exit_windows: 15,
        exit_unix: 15,
        stdout: "",
    },
    Program {
        name: "shifts",
        source: "function main(args: String[]) -> int { var x = 3; return (x << 4) + (x >> 1); };",
        exit_windows: 49,
        exit_unix: 49,
        stdout: "",
    },
    Program {
        name: "float_arithmetic",
        source: "function main(args: String[]) -> int {
            var x = 1.5; var y = 2.0;
            var r = x * y + 0.5;
            return int(r);
        };",
        exit_windows: 3,
        exit_unix: 3,
        stdout: "",
    },
    Program {
        name: "float_mod",
        source: "function main(args: String[]) -> int {
            var r = 5.5 % 2.0;
            return int(r * 10.0);
        };",
        exit_windows: 15,
        exit_unix: 15,
        stdout: "",
    },
    Program {
        name: "int_pow",
        source: "function main(args: String[]) -> int { return 2 ** 10; };",
        exit_windows: 1024,
        exit_unix: 0,
        stdout: "",
    },
    Program {
        name: "promotion",
        source: "function main(args: String[]) -> int {
            var a = 2; var b = 1.25;
            return int(a + b);
        };",
        exit_windows: 3,
        exit_unix: 3,
        stdout: "",
    },
    Program {
        name: "int_comparisons",
        source: "function main(args: String[]) -> int {
            var a = 3; var b = 5;
            if (a < b && b >= a && a != b) { return 1; }
            return 0;
        };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "float_comparisons",
        source: "function main(args: String[]) -> int {
            var a = 1.5; var b = 2.5;
            if (a < b) { return 1; }
            return 0;
        };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "bool_logic",
        source: "function main(args: String[]) -> int {
            var t = true; var f = false;
            if ((t && !f) || f) { return 1; }
            return 0;
        };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "short_circuit_calls",
        source: "function side(x: int) -> bool { return x > 0; }
         function main(args: String[]) -> int {
            if (side(1) && side(-1) || side(2)) { return 1; }
            return 0;
        };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "if_else",
        source: "function main(args: String[]) -> int {
            var x = 7;
            if (x > 10) { return 1; } else { return 2; }
        };",
        exit_windows: 2,
        exit_unix: 2,
        stdout: "",
    },
    Program {
        name: "elif_chain",
        source: "function classify(x: int) -> int {
            if (x < 0) { return -1; }
            elif (x == 0) { return 0; }
            elif (x < 10) { return 1; }
            else { return 2; }
        }
        function main(args: String[]) -> int { return classify(7); };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "while_loop",
        source: "function main(args: String[]) -> int {
            var i = 0; var sum = 0;
            while (i < 10) { sum += i; i++; }
            return sum;
        };",
        exit_windows: 45,
        exit_unix: 45,
        stdout: "",
    },
    Program {
        name: "for_loop",
        source: "function main(args: String[]) -> int {
            var sum = 0;
            for (var i = 0; i < 10; i++) { sum += i; }
            return sum;
        };",
        exit_windows: 45,
        exit_unix: 45,
        stdout: "",
    },
    Program {
        name: "loop_break",
        source: "function main(args: String[]) -> int {
            var i = 0;
            loop { if (i >= 5) { break; } i++; }
            return i;
        };",
        exit_windows: 5,
        exit_unix: 5,
        stdout: "",
    },
    Program {
        name: "for_continue",
        source: "function main(args: String[]) -> int {
            var sum = 0;
            for (var i = 0; i < 10; i++) {
                if (i % 2 == 0) { continue; }
                sum += i;
            }
            return sum;
        };",
        exit_windows: 25,
        exit_unix: 25,
        stdout: "",
    },
    Program {
        name: "switch_cases",
        source: "function main(args: String[]) -> int {
            var x = 2;
            switch (x) {
                case (1) { return 10; }
                case (2) { return 20; }
                case default { return 30; }
            }
        };",
        exit_windows: 20,
        exit_unix: 20,
        stdout: "",
    },
    Program {
        name: "switch_default",
        source: "function main(args: String[]) -> int {
            var x = 9;
            switch (x) {
                case (1) { return 10; }
                case default { return 30; }
            }
        };",
        exit_windows: 30,
        exit_unix: 30,
        stdout: "",
    },
    Program {
        name: "direct_calls",
        source: "function add(a: int, b: int) -> int { return a + b; }
         function mul(a: int, b: int) -> int { return a * b; }
         function main(args: String[]) -> int { return mul(add(2, 3), 4); };",
        exit_windows: 20,
        exit_unix: 20,
        stdout: "",
    },
    Program {
        name: "recursion_factorial",
        source: "function fact(n: int) -> int {
            if (n <= 1) { return 1; }
            return n * fact(n - 1);
        }
        function main(args: String[]) -> int { return fact(5); };",
        exit_windows: 120,
        exit_unix: 120,
        stdout: "",
    },
    Program {
        name: "recursion_fib",
        source: "function fib(n: int) -> int {
            if (n < 2) { return n; }
            return fib(n - 1) + fib(n - 2);
        }
        function main(args: String[]) -> int { return fib(10); };",
        exit_windows: 55,
        exit_unix: 55,
        stdout: "",
    },
    Program {
        name: "top_level_const",
        source: "const FACTOR = 7;
         function main(args: String[]) -> int { return FACTOR * 6; };",
        exit_windows: 42,
        exit_unix: 42,
        stdout: "",
    },
    Program {
        name: "local_const",
        source: "function main(args: String[]) -> int {
            const STEP = 3;
            var x = 0;
            for (var i = 0; i < 4; i++) { x += STEP; }
            return x;
        };",
        exit_windows: 12,
        exit_unix: 12,
        stdout: "",
    },
    Program {
        name: "ternary",
        source: "function main(args: String[]) -> int {
            var x = 7;
            return x > 5 ? 100 : 200;
        };",
        exit_windows: 100,
        exit_unix: 100,
        stdout: "",
    },
    Program {
        name: "if_expression",
        source: "function choose(n: int) -> int {
            var a = if (n > 0) { * <- 1 } else { * <- -1 };
            return a;
        }
        function main(args: String[]) -> int { return choose(5); };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "with_statement",
        source: "function base() -> int { return 9; }
         function main(args: String[]) -> int {
            with tmp in (base()) { print(tmp); }
            return 0;
         };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "9\n",
    },
    Program {
        name: "when_branch",
        source: "function main(args: String[]) -> int {
            var x = 0;
            when (os: windows) { x = 1; }
            when (os: linux) { x = 2; }
            return x;
        };",
        exit_windows: 1,
        exit_unix: 2,
        stdout: "",
    },
    Program {
        name: "print_scalars",
        source: "function main(args: String[]) -> int {
            print(1, 2.5, true);
            print();
            return 0;
        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "1 2.5 true\n\n",
    },
    Program {
        name: "compound_assignment",
        source: "function main(args: String[]) -> int {
            var x = 10;
            x += 5; x -= 3; x *= 2; x /= 4; x %= 5;
            return x;
        };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "inc_dec",
        source: "function main(args: String[]) -> int {
            var x = 5;
            var a = x++;
            var b = ++x;
            var c = x--;
            var d = --x;
            return a + b + c + d + x;
        };",
        exit_windows: 29,
        exit_unix: 29,
        stdout: "",
    },
    Program {
        name: "int_as_condition",
        source: "function main(args: String[]) -> int {
            var x = 3;
            if (x) { return 1; }
            return 0;
        };",
        exit_windows: 1,
        exit_unix: 1,
        stdout: "",
    },
    Program {
        name: "gcd",
        source: "function gcd(a: int, b: int) -> int {
            while (b != 0) {
                var t = b;
                b = a % b;
                a = t;
            }
            return a;
        }
        function main(args: String[]) -> int { return gcd(48, 18); };",
        exit_windows: 6,
        exit_unix: 6,
        stdout: "",
    },
    Program {
        name: "print_float_display",
        source: "function main(args: String[]) -> int {\n            print(1.0 / 3.0, 1000000.0);\n            return 0;\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "0.3333333333333333 1000000\n",
    },
    Program {
        name: "print_multiple_lines",
        source: "function main(args: String[]) -> int {\n            print(1);\n            print(2, 3);\n            return 0;\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "1\n2 3\n",
    },
    Program {
        name: "print_empty",
        source: "function main(args: String[]) -> int {\n            print();\n            print();\n            return 0;\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "\n\n",
    },
    Program {
        name: "float_pow",
        source: "function main(args: String[]) -> int {\n            print(2.0 ** 10.0);\n            return 0;\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "1024\n",
    },
    Program {
        name: "nested_pow",
        source: "function main(args: String[]) -> int {\n            print(2 ** 3 + 3 ** 2);\n            return 0;\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "17\n",
    },
    Program {
        name: "signed_div_rem",
        source: "function main(args: String[]) -> int {\n            print(-7 / 2, -7 % 2);\n            return 0;\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "-3 -1\n",
    },
    Program {
        name: "rem_int_min",
        source: "function main(args: String[]) -> int {\n            var min = -9223372036854775807 - 1;\n            return int(min % -1);\n        };",
        exit_windows: 0,
        exit_unix: 0,
        stdout: "",
    },
];

pub fn expected_exit(program: &Program) -> i64 {
    if cfg!(windows) {
        program.exit_windows
    } else {
        program.exit_unix
    }
}
