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
Definition either n := if n <? 0 then signed n else raw_error (Some n).
Lemma signed_bounds n : -maximum<=signed n<0.
Proof. unfold signed;destruct (_ && _) eqn:T;[apply andb_true_iff in T as [A B];apply Z.leb_le in A,B|];unfold minimum,maximum,fallback in *;lia. Qed.
Lemma signed_preserved n : -maximum<=n<= -minimum -> signed n=n.
Proof. intros [A B];apply Z.leb_le in A,B;unfold signed;rewrite A,B;reflexivity. Qed.
Lemma either_bounds n : -maximum<=either n<0.
Proof. unfold either;destruct (n<?0);[apply signed_bounds|apply raw_negative]. Qed.
Lemma either_raw n : 1<=n<=4095 -> either n= -n.
Proof. intros H;unfold either;destruct (n<?0) eqn:E;[apply Z.ltb_lt in E;lia|apply raw_preserved;assumption]. Qed.
Lemma either_signed n : -4095<=n<0 -> either n=n.
Proof. intros H;unfold either;destruct (n<?0) eqn:E;[apply signed_preserved;unfold minimum,maximum;lia|apply Z.ltb_ge in E;lia]. Qed.
Lemma raw_invalid n : n<1 \/ maximum<n -> raw_error (Some n)= -fallback.
Proof. unfold raw_error;destruct (_ && _) eqn:T;[apply andb_true_iff in T as [A B];apply Z.leb_le in A,B;unfold minimum in *;lia|reflexivity]. Qed.
Lemma signed_invalid n : n< -maximum \/ 0<=n -> signed n= -fallback.
Proof. unfold signed;destruct (_ && _) eqn:T;[apply andb_true_iff in T as [A B];apply Z.leb_le in A,B;unfold minimum in *;lia|reflexivity]. Qed.
Lemma either_invalid n : n< -maximum \/ n=0 \/ maximum<n -> either n= -fallback.
Proof. intros H. unfold either;destruct (n<?0) eqn:S;[apply Z.ltb_lt in S;apply signed_invalid|apply Z.ltb_ge in S;apply raw_invalid];unfold maximum in *;lia. Qed.
