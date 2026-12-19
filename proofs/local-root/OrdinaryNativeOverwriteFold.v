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
(* Only the cursor and credit change on a settled span move. The existing
   frontier verifier supplies equality of these admitted obligations. *)
Record LeaseView := {
  root_receipt : nat;
  file_version : nat;
  unfinished_cleanup : Credit;
}.

Inductive ReplenishPhase := BeforeMove | FirstSpanCopy | BothSpanCopies.

Definition replenish (view : LeaseView) (bound : bool) (phase : ReplenishPhase)
    (range fold cleanup available : Credit) : option (LeaseView * Credit) :=
  match bound, phase with
  | false, BothSpanCopies =>
      option_map (fun left => (view, left))
        (funded_overwrite (unfinished_cleanup view) range fold cleanup available)
  | _, _ => None
  end.

Theorem no_replenish_during_a_bound view phase a f c free :
  replenish view true phase a f c free = None.
Proof. reflexivity. Qed.

Theorem one_span_copy_never_admits view held a f c free :
  replenish view held FirstSpanCopy a f c free = None.
Proof. destruct held; reflexivity. Qed.

Theorem insufficient_successor_credit_cannot_admit view a f c free :
  funded_overwrite (unfinished_cleanup view) a f c free = None ->
  replenish view false BothSpanCopies a f c free = None.
Proof. intros H. unfold replenish. now rewrite H. Qed.

Theorem settled_span_does_not_spend_prior_cleanup_or_fold_unfunded
    view held phase a f c free next left :
  replenish view held phase a f c free = Some (next, left) ->
  held = false /\ phase = BothSpanCopies /\ view = next /\
  exists after_prior after_fold terminal,
    spend (unfinished_cleanup view) free = Some after_prior /\
    spend f left = Some after_fold /\ spend c after_fold = Some terminal.
Proof.
  destruct held, phase; try discriminate.
  unfold replenish.
  destruct (funded_overwrite (unfinished_cleanup view) a f c free) eqn:F;
    try discriminate.
  intros H; inversion H; subst next left.
  repeat split.
  eapply acknowledged_overwrite_keeps_funded_fold; eauto.
Qed.

Print Assumptions no_replenish_during_a_bound.
Print Assumptions one_span_copy_never_admits.
Print Assumptions insufficient_successor_credit_cannot_admit.
Print Assumptions settled_span_does_not_spend_prior_cleanup_or_fold_unfunded.

(* The cold scan and the post-rollover scan must both read the same
   cleanup obligation. None is a failed observation, not an empty head. *)
Definition verified_replenish (expected : nat) (before after : option nat)
    (view : LeaseView) (bound : bool) (phase : ReplenishPhase)
    (a f c free : Credit) :=
  match before, after with
  | Some prior, Some next =>
      if andb (Nat.eqb expected prior) (Nat.eqb expected next)
      then replenish view bound phase a f c free else None
  | _, _ => None
  end.

Theorem no_replenish_after_cleanup_read_fault expected before view held phase a f c free :
  verified_replenish expected before None view held phase a f c free = None.
Proof. destruct before; reflexivity. Qed.

Theorem verified_replenish_matches_both_cleanup_reads
    expected before after view held phase a f c free result :
  verified_replenish expected before after view held phase a f c free = Some result ->
  before = Some expected /\ after = Some expected.
Proof.
  unfold verified_replenish.
  destruct before as [x|], after as [y|]; try discriminate.
  destruct (andb (Nat.eqb expected x) (Nat.eqb expected y)) eqn:E; try discriminate.
  intros _. apply Bool.andb_true_iff in E. destruct E as [X Y].
  apply Nat.eqb_eq in X. apply Nat.eqb_eq in Y. subst. auto.
Qed.

Print Assumptions no_replenish_after_cleanup_read_fault.
Print Assumptions verified_replenish_matches_both_cleanup_reads.

(* The shared planner discounts the data-addressable member. Raw append
   additionally counts the trailing label when reserving recovery credit.
   Add only their difference at the planner boundary. A positive quote
   excludes the degenerate saturating-subtraction case. *)
Theorem planner_credit_covers_the_append_reserve window needed planner append :
  0 < needed -> planner <= append ->
  needed + (append - planner) <= window - planner ->
  needed <= window - append.
Proof. lia. Qed.

Print Assumptions planner_credit_covers_the_append_reserve.
