(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* Linux positioned data requests: a signed file extent and an unsigned
   32-bit data length. Empty data requests are representable at a valid offset. *)
Definition file_limit := 2^63-1.
Definition sqe_limit := 2^32-1.
Definition end_fits off len := off + len <=? file_limit.
Definition positional off len :=
 if end_fits off len && (len <=? sqe_limit) then Some (off,len) else None.
Theorem positional_exact off len a b : positional off len=Some (a,b) <->
 a=off /\ b=len /\ off+len<=file_limit /\ len<=sqe_limit.
Proof. unfold positional, end_fits; destruct (_ && _) eqn:E.
 - apply andb_true_iff in E as [A B]. apply N.leb_le in A,B.
   split; [intros [=]; subst; auto|intros [-> [-> _]]; reflexivity].
 - split; [discriminate|intros [_ [_ [A B]]]]. exfalso.
   apply N.leb_le in A,B. rewrite A,B in E; discriminate. Qed.
Lemma positional_excludes_cursor off len a b : positional off len=Some(a,b) -> a<>2^64-1.
Proof. intros H. apply positional_exact in H. unfold file_limit in H.
 change (a<>18446744073709551615). change (a=off /\ b=len /\ off+len<=9223372036854775807 /\ len<=sqe_limit) in H; lia. Qed.

(* Discard and write-zeroes take nonempty 64-bit byte lengths, unlike the
   32-bit length of a data SQE. Both use the same signed exclusive end. *)
Definition mutation off len := negb (len =? 0) && end_fits off len.
Theorem mutation_exact off len : mutation off len = true <->
 0 < len /\ off + len <= file_limit.
Proof. unfold mutation, end_fits. rewrite andb_true_iff, negb_true_iff, N.eqb_neq, N.leb_le. lia. Qed.
Lemma fallback_piece_inside off len written bound : mutation off len = true ->
 written < len -> 0 < bound -> let chunk := N.min (len-written) bound in
 0 < chunk /\ chunk <= bound /\ off+written+chunk <= off+len /\ off+len <= file_limit.
Proof. intros A W B. apply mutation_exact in A. destruct (N.min_spec (len-written) bound); lia. Qed.
