(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import ZArith Lia.
Open Scope Z_scope.
(* Eight 4096-byte logical blocks over 4032-byte canonical payloads. End is
   exclusive; the ninth payload holds only the final 512 bytes. *)
Definition allowed off len := 0<=off /\ 0<len /\ off+len<=32768 /\
 (len<=4032 \/ (len=4096 /\ exists k, off=4096*k)).
(* The fixed ublk device accepts one logical block per data request.
   Short byte ranges admitted by the cluster RPC are not sector I/O rights. *)
Definition device_block sector count :=
 if ((0<=?sector) && (sector<?64) && (sector mod 8=?0) && (count=?8))%bool
 then Some (sector/8) else None.
(* The writer carrier and voter use the same enrolled capacity. Check the
   end of a whole request, not just its start. *)
Definition canonical_sector (capacity block len : Z) :=
 ((0 <=? block) && (len =? 4096) && (4096 * block + len <=? capacity))%bool.
Theorem canonical_sector_exact capacity blocks block len :
 capacity = 4096 * blocks -> canonical_sector capacity block len = true <->
 0 <= block < blocks /\ len = 4096.
Proof.
 intros ->. unfold canonical_sector. repeat rewrite Bool.andb_true_iff.
 rewrite Z.leb_le, Z.eqb_eq, Z.leb_le. lia.
Qed.
(* The authenticated domain is an exact (genesis, capacity) pair in
   this model. The implementation uses a collision-resistant digest. *)
Definition acquire_for_geometry genesis capacity chosen offered (grant : Z) :=
 if ((genesis =? chosen) && (capacity =? offered))%bool then Some grant else None.
Theorem granted_requires_enrolled_geometry genesis capacity chosen offered (grant : Z) :
 acquire_for_geometry genesis capacity chosen offered grant = Some grant ->
 genesis = chosen /\ capacity = offered.
Proof.
 unfold acquire_for_geometry. destruct (_ && _)%bool eqn:B; [|discriminate].
 intros _. apply Bool.andb_true_iff in B as [L R]. now apply Z.eqb_eq in L, R.
Qed.
Theorem device_block_exact sector count k : device_block sector count=Some k <->
 0<=k<8 /\ 512*sector=4096*k /\ 512*count=4096.
Proof. unfold device_block. split.
 - destruct (_ && _)%bool eqn:B; [|discriminate]. intros [= <-].
   repeat rewrite Bool.andb_true_iff in B. destruct B as [[[L U] R] C].
   apply Z.leb_le in L. apply Z.ltb_lt in U. apply Z.eqb_eq in R,C.
   pose proof (Z.div_mod sector 8 ltac:(lia)). lia.
 - intros [K [S C]]. assert (sector=8*k) as -> by lia. assert (count=8) as -> by lia.
   rewrite Z.mul_comm, Z.mod_mul, Z.div_mul by lia.
   assert ((0<=?k*8)=true) as L by (apply Z.leb_le;lia).
   assert ((k*8<?64)=true) as U by (apply Z.ltb_lt;lia). now rewrite L,U. Qed.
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

(* Zeroing the left block is an ordinary committed overwrite. In particular
   it cannot discard the part of its right neighbour in the same frame. *)
Theorem zero_after_neighbour k old neighbour :
 let before := publish_block (k+1) old neighbour in
 let after := publish_block k before (fun _ => 0) in
 (forall i, 0<=i<4096 -> after (4096*k+i)=0 /\
                         after (4096*(k+1)+i)=neighbour i) /\
 (forall p, p<4096*k \/ 4096*(k+2)<=p -> after p=old p).
Proof. cbv zeta. split.
 - intros i I. split; [now apply one_block_exact|].
   rewrite one_block_preserves_neighbour by lia. now apply one_block_exact.
 - intros p P. rewrite !one_block_preserves_neighbour by lia. reflexivity. Qed.
