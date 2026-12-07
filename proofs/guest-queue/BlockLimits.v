(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Lia Bool.
From TideGuest Require Import ReadOnlyBlock.
Import ListNotations.
Open Scope N_scope.
Definition segments : N := 32.
Definition budget : N := 131072.
Definition segment_bytes := budget / segments.
Fixpoint total (xs:list N) := match xs with []=>0 | n::rest=>n+total rest end.
Definition profile xs := N.of_nat(length xs)<=segments /\ Forall (fun n=>0<n /\ n<=segment_bytes) xs.
Lemma sum_bound xs : Forall (fun n=>0<n /\ n<=segment_bytes) xs -> total xs<=N.of_nat(length xs)*segment_bytes.
Proof. induction 1;[reflexivity|]; cbn [total length]; rewrite Nat2N.inj_succ,N.mul_succ_l;lia. Qed.
Theorem offered_fits xs : profile xs -> total xs<=budget.
Proof. intros [L H];apply sum_bound in H;unfold segments,segment_bytes,budget in *;change (total xs<=N.of_nat (length xs)*4096) in H;lia. Qed.
Theorem accepted_read xs sector cap flush : profile xs -> 0<total xs -> total xs mod 512=0 -> sector*512+total xs<=cap ->
 eval (Q 0 sector 0 (total xs) cap flush) policy=ReadData.
Proof. intros P H A B;apply read_exact;unfold readable;cbn [opcode input output ReadOnlyBlock.sector capacity];pose proof (offered_fits _ P);unfold budget in *;intuition. Qed.
Theorem old_pair_overpromised : 2<=segments /\ 131072<=131072 /\ budget<total [131072;131072].
Proof. vm_compute;intuition discriminate. Qed.
Definition usable size_max seg_max := size_max && seg_max.
Theorem both_limits_required s n : usable s n=true <-> s=true /\ n=true.
Proof. apply andb_true_iff. Qed.
