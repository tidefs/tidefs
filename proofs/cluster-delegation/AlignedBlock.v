(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.
(* Eight 4096-byte logical blocks over 4032-byte canonical payloads. End is
   exclusive; the ninth payload holds only the final 512 bytes. *)
Definition allowed off len := 0<=off /\ 0<len /\ off+len<=32768 /\
 (len<=4032 \/ (len=4096 /\ exists k, off=4096*k)).
Theorem aligned_block_frame_pair k : 0<=k<8 ->
 (4096*k)/4032=k /\ (4096*k+4095)/4032=k+1.
Proof. intro H. split; symmetry.
 - apply Z.div_unique with (r:=64*k); [left;lia|lia].
 - apply Z.div_unique with (r:=64*k+63); [left;lia|lia]. Qed.
Theorem admitted_range_needs_at_most_two off len : allowed off len ->
 (off+len-1)/4032 <= off/4032+1.
Proof. intros (O & L & E & [Small|[-> [k ->]]]).
 - pose proof (Z.div_mod off 4032 ltac:(lia)). pose proof (Z.mod_pos_bound off 4032 ltac:(lia)).
   assert ((off+len-1)/4032<off/4032+2) by (apply Z.div_lt_upper_bound; lia). lia.
 - destruct (aligned_block_frame_pair k ltac:(lia)) as [A B].
   replace (4096*k+4096-1) with (4096*k+4095) by lia. lia. Qed.
(* One accepted log position stages both canonical frames then publishes the
   new map. Points outside the logical block (including neighbours sharing a
   physical payload) keep their old byte, not zeros. *)
Definition publish_block k (old fresh:Z->Z) pos :=
 if ((4096*k<=?pos) && (pos<?4096*(k+1)))%bool then fresh (pos-4096*k) else old pos.
Theorem one_block_exact k old fresh i : 0<=i<4096 ->
 publish_block k old fresh (4096*k+i)=fresh i.
Proof. intros H. unfold publish_block. destruct (Z.leb_spec (4096*k) (4096*k+i)); [|lia].
 destruct (Z.ltb_spec (4096*k+i) (4096*(k+1))); simpl;[f_equal;lia|lia]. Qed.
Theorem one_block_preserves_neighbour k old fresh pos : pos<4096*k \/ 4096*(k+1)<=pos ->
 publish_block k old fresh pos=old pos.
Proof. intros H. unfold publish_block. destruct (Z.leb_spec (4096*k) pos);
 destruct (Z.ltb_spec pos (4096*(k+1))); simpl; auto; lia. Qed.

(* Independently committed adjacent writes can straddle the same canonical
   payload. Assume the successor applies to the actual preceding image. *)
Theorem adjacent_commits_preserve_both k old left right :
 0<=k<7 -> let next := publish_block (k+1) (publish_block k old left) right in
 (forall i, 0<=i<4096 -> next (4096*k+i)=left i /\ next (4096*(k+1)+i)=right i) /\
 (forall p, p<4096*k \/ 4096*(k+2)<=p -> next p=old p).
Proof. intros K; cbv zeta. split.
 - intros i I; split.
   + rewrite one_block_preserves_neighbour by lia. now apply one_block_exact.
   + now apply one_block_exact.
 - intros p P. rewrite !one_block_preserves_neighbour by lia. reflexivity. Qed.
