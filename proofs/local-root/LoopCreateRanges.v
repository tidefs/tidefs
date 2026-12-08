(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* Linux supplies the backing inode identity of the open loop device and its
   byte offset. A partition's start is relative to that loop. The adapter
   checks all additions and gives the existing sorted-range check half-open
   spans in backing coordinates. This models neither concurrent changes by
   a privileged administrator nor identities under arbitrary block stacks. *)
Definition backing_start (loop_offset partition_start : nat) :=
  loop_offset + partition_start.

Definition backing_end (loop_offset partition_start size : nat) :=
  backing_start loop_offset partition_start + size.

Definition before end_of_first start_of_second := end_of_first <= start_of_second.

Theorem one_loop_preserves_order offset a b :
  before a b <-> before (backing_start offset a) (backing_start offset b).
Proof.
  unfold before, backing_start. induction offset as [|offset [F G]]; simpl.
  - split; exact (fun h => h).
  - split.
    + intro H. apply le_n_S. exact (F H).
    + intro H. apply G. apply le_S_n. exact H.
Qed.

(* The adapter sorts by backing start; no same-backing member can be admitted
   when the first ends after the second starts. The ordering assumption is
   supplied by the existing sorted check, not by the loop device numbers. *)
Definition admitted (same_backing : bool) (first_end second_start : nat) :=
  if same_backing then Nat.leb first_end second_start else true.

Lemma leb_sound a b : Nat.leb a b = true -> a <= b.
Proof.
  revert b. induction a as [|a IH]; intros [|b] H; simpl in H.
  - constructor.
  - induction b; [constructor; constructor | constructor; assumption].
  - discriminate.
  - apply le_n_S. apply IH. exact H.
Qed.

Theorem admission_excludes_overlap a_off a_start a_size b_off b_start :
  admitted true (backing_end a_off a_start a_size)
                (backing_start b_off b_start) = true ->
  before (backing_end a_off a_start a_size) (backing_start b_off b_start).
Proof. unfold admitted, before. apply leb_sound. Qed.

Example two_overlapping_loop_mappings_refuse :
  admitted true (backing_end 0 1 4) (backing_start 3 1) = false.
Proof. reflexivity. Qed.

Example adjacent_loop_mappings_are_disjoint :
  admitted true (backing_end 0 1 4) (backing_start 5 0) = true.
Proof. reflexivity. Qed.

Print Assumptions one_loop_preserves_order.
Print Assumptions admission_excludes_overlap.
