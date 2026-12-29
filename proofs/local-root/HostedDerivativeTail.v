(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.

(* The serial singleton no longer owes a second publication. A real pair
   or interrupted attachment remains a guarded recovery obligation. *)
Inductive phase := Canonical | Marker | Receipt | Complete | Fenced.
Module RootProjection.
Import ListNotations.
Inductive evidence := Failed | Present | Absent.
Inductive action := Refuse | Guarded | Project.
Definition choose (eligible vacant clear : bool) (strict : evidence) :=
  if eligible && vacant && clear then
    match strict with Failed => Refuse | Present => Guarded | Absent => Project end
  else Guarded.
Theorem no_unchecked_omission e v c s : choose e v c s = Project <->
  e = true /\ v = true /\ c = true /\ s = Absent.
Proof. destruct e,v,c,s; cbn; intuition discriminate. Qed.
Theorem error_is_not_absence e v c : choose e v c Failed <> Project.
Proof. destruct e,v,c; discriminate. Qed.
(* Materialization validates one complete set of rows. The bit is the
   zero-link predicate, checked against directory reachability. *)
Definition inode := (nat * bool)%type.
Definition projected (rows : list inode) := map fst (filter snd rows).
Lemma selected_only rows id : In id (projected rows) <-> In (id,true) rows.
Proof.
  unfold projected. rewrite in_map_iff.
  split.
  - intros [[k z] [E H]]. apply filter_In in H. cbn in E, H.
    destruct H as [Hin Hz]. subst. exact Hin.
  - intro H. exists (id, true). split; [reflexivity|].
    apply filter_In. split; [exact H|reflexivity].
Qed.
Definition recover (writable : bool) rows := if writable then projected rows else [].
Theorem no_readonly_reap rows : recover false rows = [].
Proof. reflexivity. Qed.
Theorem exact_after_loss rows id : In id (recover true rows) <-> In (id,true) rows.
Proof. apply selected_only. Qed.
Theorem cut_before_selection old next id :
  ~ In (id,true) old -> In (id,true) next ->
  ~ In id (recover true old) /\ In id (recover true next).
Proof. rewrite !exact_after_loss. auto. Qed.
End RootProjection.
Print Assumptions RootProjection.no_unchecked_omission.
Print Assumptions RootProjection.error_is_not_absence.
Print Assumptions RootProjection.no_readonly_reap.
Print Assumptions RootProjection.cut_before_selection.
Print Assumptions RootProjection.exact_after_loss.

(* A selected zero-link inode, not a derivative orphan log, requires
   cleanup. A raw write without its placement receipt is not a Pool
   object. Its presence does not issue a deletion ticket. *)
Module DerivativeRecovery.
Definition reconcile (selected_zero_link : bool) (_ : phase) := selected_zero_link.
Definition delete_receipted (empty verified_pair : bool) := empty && verified_pair.
Theorem selected_reconciled_without_receipt p :
  reconcile true p = true /\ delete_receipted true false = false.
Proof. split; reflexivity. Qed.
Theorem deletion_requires_pair empty verified :
  delete_receipted empty verified = true -> empty = true /\ verified = true.
Proof. apply andb_true_iff. Qed.
Theorem no_marker_authority p : reconcile false p = false.
Proof. reflexivity. Qed.
End DerivativeRecovery.

(* A guarded write can leave a body without its receipt. Abort just that
   exact unpublished tail. No receipt deletion or history search. *)
Module AbortMarker.
Definition may_abort (selected final_frame bytes_match zero_links receipt : bool) :=
  selected && final_frame && bytes_match && zero_links && negb receipt.
Theorem abort_only_unpublished a b c d e : may_abort a b c d e = true ->
  a = true /\ b = true /\ c = true /\ d = true /\ e = false.
Proof. destruct a,b,c,d,e; simpl; intros; try discriminate; auto. Qed.
Theorem crash_before_inode_cleanup has_tail :
  may_abort true has_tail true true false = has_tail /\
  DerivativeRecovery.reconcile true Marker = true.
Proof. destruct has_tail; split; reflexivity. Qed.
End AbortMarker.
