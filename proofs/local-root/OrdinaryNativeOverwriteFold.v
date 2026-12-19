(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import OrdinaryIntentBound.
Import ListNotations.

(* The recovered authenticated, resident, unsplit extent backs the entire
   file in this lane. Bound range bytes separately from replacement bytes.
   No read of an unselected intent key can contribute to the replacement. *)
Definition patch_extent {Byte} range_limit off (patch base : list Byte) :=
  if (0 <? length patch) && (length patch <=? range_limit) &&
     (off + length patch <=? length base)
  then Some (firstn off base ++ patch ++ skipn (off + length patch) base)
  else None.

Theorem patch_preserves_extent_bound {Byte} limit off (patch base next : list Byte) :
  patch_extent limit off patch base = Some next ->
  next = firstn off base ++ patch ++ skipn (off + length patch) base /\
  length next = length base /\ (0 < length patch <= limit).
Proof.
  unfold patch_extent.
  destruct ((0 <? length patch) && (length patch <=? limit) &&
    (off + length patch <=? length base)) eqn:H; try discriminate.
  inversion 1; subst next. repeat rewrite andb_true_iff in H.
  destruct H as [[nonempty small] within].
  apply Nat.ltb_lt in nonempty. apply Nat.leb_le in small, within.
  split; [reflexivity|]. split.
  - rewrite !length_app, length_firstn, length_skipn, Nat.min_l by lia. lia.
  - lia.
Qed.

Fixpoint apply_selected {Byte} limit (rows : list (nat * list Byte)) (base : list Byte) :=
  match rows with
  | [] => Some base
  | (off,payload) :: rest =>
      match patch_extent limit off payload base with
      | Some next => apply_selected limit rest next
      | None => None
      end
  end.

Theorem shape_of_all_recovered_patches {Byte} limit rows (base next : list Byte) :
  apply_selected limit rows base = Some next -> length next = length base.
Proof.
  revert base. induction rows as [|[off payload] rest IH]; intros base H; simpl in H.
  - now inversion H.
  - destruct (patch_extent limit off payload base) as [mid|] eqn:Hmid; try discriminate.
    apply patch_preserves_extent_bound in Hmid as [_ [Hshape _]]. now rewrite (IH _ H), Hshape.
Qed.

(* One warm quote covers exactly the cold seven-object publication geometry
   if the selected root, single extent and other object widths did not
   change. 17 records count seven payload/receipt pairs, the Pool pair and
   a possible high-water refill. Header, placement and stop are in framing. *)
Definition seven_object_quote extent other_bodies framing : Credit :=
  {| bytes := extent + other_bodies + framing; records := 17 |}.

Theorem same_fold_width_on_cold_replay {Byte} range_limit file_limit rows
  (base next : list Byte) other_bodies framing :
  length base <= file_limit -> apply_selected range_limit rows base = Some next ->
  length next <= file_limit /\
  seven_object_quote (length base) other_bodies framing =
  seven_object_quote (length next) other_bodies framing.
Proof.
  intros limit selected.
  apply shape_of_all_recovered_patches in selected. now rewrite selected.
Qed.

(* A pre-existing unbound head can cost two retirement writes before any
   new range. Pay for those records as well as future cleanup, without
   charging a second simultaneously live zero stop. No selection is
   permitted when any dimension fails. *)
Definition funded_overwrite old_cleanup append fold new_cleanup available :=
  match spend old_cleanup available with
  | None => None
  | Some remaining => admit append fold new_cleanup remaining
  end.

Theorem acknowledged_overwrite_keeps_funded_fold old_cleanup append fold new_cleanup available left :
  funded_overwrite old_cleanup append fold new_cleanup available = Some left ->
  exists after_old after_fold final,
    spend old_cleanup available = Some after_old /\
    spend fold left = Some after_fold /\ spend new_cleanup after_fold = Some final.
Proof.
  unfold funded_overwrite. destruct (spend old_cleanup available) as [remaining|] eqn:E;
    try discriminate. intros H.
  apply admitted_append_leaves_fold_and_cleanup in H as [after [final [A B]]].
  exists remaining, after, final. split; [reflexivity|]. now split.
Qed.

Example accepts_8k_file_without_growing_4k_request :
  let base := repeat 0 8192 in
  (option_map (@length nat) (patch_extent 4096 31 [1] base) = Some 8192) /\
  patch_extent 4096 0 (repeat 1 4097) base = None.
Proof. vm_compute; auto. Qed.

Print Assumptions patch_preserves_extent_bound.
Print Assumptions shape_of_all_recovered_patches.
Print Assumptions same_fold_width_on_cold_replay.
Print Assumptions acknowledged_overwrite_keeps_funded_fold.
Print Assumptions accepts_8k_file_without_growing_4k_request.
