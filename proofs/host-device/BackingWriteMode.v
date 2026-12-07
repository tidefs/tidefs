(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool NArith.
(* The dispatcher owns a duplicate, not a fresh open file description. Its
   status flags must remain stable from admission through completion. *)
Inductive decision := BadAccess | AppendPosition | Admit.
Definition check (writable append positioned : bool) :=
 if writable then if append && positioned then AppendPosition else Admit else BadAccess.
Theorem positioned_exact w a : check w a true = Admit <-> w = true /\ a = false.
Proof. destruct w,a; cbn; intuition congruence. Qed.
Theorem barrier_exact w a : check w a false = Admit <-> w = true.
Proof. destruct w,a; cbn; intuition congruence. Qed.
Definition write_target w a (off eof:N) := match check w a true with
 | Admit => Some (if a then eof else off) | _ => None end.
Theorem target_exact w a off eof k : write_target w a off eof = Some k <->
 w = true /\ a = false /\ k = off.
Proof. destruct w,a; cbn; intuition congruence. Qed.
