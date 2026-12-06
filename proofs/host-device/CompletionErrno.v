(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia Bool.
(* A raw OS errno is positive. A failed CQE or ublk completion is already
   negative. Reject malformed values without ever negating i32::MIN. *)
Local Open Scope Z_scope.
Definition maximum := 4095.
Definition minimum := 1. Definition fallback := 5.
Definition raw_error r := match r with Some n=>if (minimum<=?n) && (n<=?maximum) then -n else -fallback | None=> -fallback end.
Lemma raw_negative r : -maximum<=raw_error r<0.
Proof. destruct r;cbn [raw_error];[destruct (_ && _) eqn:T|];try (apply andb_true_iff in T as [A B];apply Z.leb_le in A,B);unfold minimum,maximum,fallback in *;lia. Qed.
Lemma raw_preserved n : 1<=n<=maximum -> raw_error (Some n)= -n.
Proof. intros [A B];apply Z.leb_le in A,B;change ((if (1<=?n) && (n<=?maximum) then -n else -fallback)= -n);now rewrite A,B. Qed.

Definition signed n := if (-maximum<=?n) && (n<=? -minimum) then n else -fallback.
Lemma signed_bounds n : -maximum<=signed n<0.
Proof. unfold signed;destruct (_ && _) eqn:T;[apply andb_true_iff in T as [A B];apply Z.leb_le in A,B|];unfold minimum,maximum,fallback in *;lia. Qed.
Lemma signed_preserved n : -maximum<=n<= -minimum -> signed n=n.
Proof. intros [A B];apply Z.leb_le in A,B;unfold signed;rewrite A,B;reflexivity. Qed.
