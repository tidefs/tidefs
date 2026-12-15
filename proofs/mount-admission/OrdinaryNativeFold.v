(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
(* Dependencies are complete and durable before a normal selector may
   select the successor. Retiring the intent head requires the durable
   successor, not just its prepared witness. *)
From Stdlib Require Import List Arith Bool PeanoNat.
Section Fold.
Context {File Range : Type}.
Variable patch : File -> Range -> File.
Variable old : File.
Variable log : list Range.
Definition image := fold_left patch log old.
Inductive Phase := Pending | Prepared | Selected | Retired.
Definition committed p :=
  match p with Pending | Prepared => old | Selected | Retired => image end.
Definition active p :=
  match p with Pending | Prepared => log | Selected | Retired => nil end.
Definition cold p := fold_left patch (active p) (committed p).

Theorem cut_never_loses_acknowledged_ranges p : cold p = image.
Proof. now destruct p. Qed.

Theorem prepared_witness_does_not_authorize_retirement :
  committed Prepared = old /\ active Prepared = log.
Proof. auto. Qed.

Theorem selected_root_does_not_replay_covered_ranges :
  cold Selected = committed Selected /\ cold Retired = committed Selected.
Proof. auto. Qed.
End Fold.
Print Assumptions cut_never_loses_acknowledged_ranges.
Print Assumptions prepared_witness_does_not_authorize_retirement.
Print Assumptions selected_root_does_not_replay_covered_ranges.

Section Retirement.
Definition covered (transaction generation anchor_transaction base target inode_version : nat) :=
  andb (anchor_transaction <? transaction)
    (andb (base <? target) (andb (target <=? generation) (target <=? inode_version))).

Theorem no_uncovered_entry_can_be_retired (rows : list (nat * nat * nat * nat)) tx gen :
  forallb (fun '(anchor, base, target, version) => covered tx gen anchor base target version) rows = true ->
  forall anchor base target version, In (anchor, base, target, version) rows ->
    anchor < tx /\ base < target /\ target <= gen /\ target <= version.
Proof.
  intros H a b t v member. apply forallb_forall with (x := (a,b,t,v)) in H; auto.
  unfold covered in H. repeat rewrite andb_true_iff in H.
  now repeat (rewrite Nat.ltb_lt in H || rewrite Nat.leb_le in H).
Qed.
End Retirement.
Print Assumptions no_uncovered_entry_can_be_retired.

Section Reuse.
Variable covered : bool.
Variable old_head : nat.
Inductive Step := BeforeRetire | HeadSealed | CleanupSealed | NewHeadSealed.
Definition readable_head s :=
  match s with
  | BeforeRetire => old_head
  | HeadSealed | CleanupSealed => 0
  | NewHeadSealed => 1
  end.
Definition allowed s :=
  match s with BeforeRetire => True | _ => covered = true end.
Definition reuses_slot_zero s :=
  match s with NewHeadSealed => True | _ => False end.
Theorem reuse_requires_covered_and_hidden_old_slots s :
  allowed s -> reuses_slot_zero s ->
  covered = true /\ readable_head HeadSealed = 0 /\ readable_head s = 1.
Proof. now destruct s. Qed.
End Reuse.
Print Assumptions reuse_requires_covered_and_hidden_old_slots.

Section WholeFile.
Context {File : Type}.
Variable old : File.
(* The bounded checkpoint lane is admitted only after the carrier verifies
   every selected pending row is an exact overwrite of this same file. *)
Definition overwrite_all (_ : File) (new : File) := new.
Fixpoint last_replacement (base : File) (rows : list File) : File :=
  match rows with nil => base | next :: rest => last_replacement next rest end.

Theorem complete_replacements_fold_to_final_row (rows : list File) (base : File) :
  fold_left overwrite_all rows base = last_replacement base rows.
Proof. induction rows as [| r rest ih] in base |- *; simpl; auto. Qed.

Theorem cut_of_whole_file_fold_keeps_last_acknowledged_row rows p :
  cold overwrite_all old rows p = last_replacement old rows.
Proof.
  rewrite cut_never_loses_acknowledged_ranges.
  apply complete_replacements_fold_to_final_row.
Qed.
End WholeFile.
Print Assumptions complete_replacements_fold_to_final_row.
Print Assumptions cut_of_whole_file_fold_keeps_last_acknowledged_row.

Section ExtentMapEdit.
Import ListNotations.
Context {Body : Type}.
(* Each row represents a receipted, content-key-checked extent map. Only a
   unique owner row may be replaced; all other rows retain their identity. *)
Definition edit_map (owner : nat) (body : Body) (rows : list (nat * Body)) :=
  match filter (fun r => fst r =? owner) rows with
  | [_] => Some (map (fun r => if fst r =? owner then (owner, body) else r) rows)
  | _ => None
  end.

Theorem no_map_or_duplicate_owner_refuses owner body rows :
  length (filter (fun r : nat * Body => fst r =? owner) rows) <> 1 ->
  edit_map owner body rows = None.
Proof.
  unfold edit_map. destruct (filter _ rows) as [|r [|s rest]]; cbn; congruence.
Qed.

Theorem unrelated_map_keeps_exact_row owner body rows after j id old :
  id <> owner -> nth_error rows j = Some (id, old) ->
  edit_map owner body rows = Some after ->
  nth_error after j = Some (id, old).
Proof.
  unfold edit_map. intros Different Row Edit.
  destruct (filter _ rows) as [|r [|s rest]]; try discriminate.
  inversion Edit; subst after. rewrite nth_error_map, Row; simpl.
  now rewrite (proj2 (Nat.eqb_neq id owner) Different).
Qed.

(* The new locator is assigned after the highest end of all admitted maps,
   not just after the old target. This assumes that checked ends did not
   overflow and the new range fits. It does not prove a global allocator. *)
Theorem fresh_locator_not_inside_retained_extent (ends : list nat) e x :
  In e ends -> fold_right Nat.max 1 ends <= x -> e <= x.
Proof.
  intros Member Above. eapply Nat.le_trans; [|exact Above].
  clear Above x. induction ends as [|a rest IH]; simpl in *.
  - contradiction.
  - destruct Member as [<-|Member]. apply Nat.le_max_l.
    eapply Nat.le_trans. now apply IH. apply Nat.le_max_r.
Qed.
End ExtentMapEdit.
Print Assumptions no_map_or_duplicate_owner_refuses.
Print Assumptions unrelated_map_keeps_exact_row.
Print Assumptions fresh_locator_not_inside_retained_extent.
