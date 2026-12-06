(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* Linux positioned data requests: a signed file extent and an unsigned
   32-bit data length. Empty data requests are representable at a valid offset. *)
Definition file_limit := 2^63-1.
Definition sqe_limit := 2^32-1.
Definition positional off len :=
 if (off + len <=? file_limit) && (len <=? sqe_limit) then Some (off,len) else None.
Theorem positional_exact off len a b : positional off len=Some (a,b) <->
 a=off /\ b=len /\ off+len<=file_limit /\ len<=sqe_limit.
Proof. unfold positional; destruct (_ && _) eqn:E.
 - apply andb_true_iff in E as [A B]. apply N.leb_le in A,B.
   split; [intros [=]; subst; auto|intros [-> [-> _]]; reflexivity].
 - split; [discriminate|intros [_ [_ [A B]]]]. exfalso.
   apply N.leb_le in A,B. rewrite A,B in E; discriminate. Qed.
Lemma positional_excludes_cursor off len a b : positional off len=Some(a,b) -> a<>2^64-1.
Proof. intros H. apply positional_exact in H. unfold file_limit in H.
 change (a<>18446744073709551615). change (a=off /\ b=len /\ off+len<=9223372036854775807 /\ len<=sqe_limit) in H; lia. Qed.
