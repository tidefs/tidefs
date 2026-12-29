(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One VFS-checked two-parent change. A kernel name lookup cannot walk
   the candidate until completion. Only a complete, successful selection
   and the final carrier boundary release a successful reply. The orphan
   is retained for a live handle; a stale plan makes no namespace edit. *)
Inductive phase := Unissued | Posted | Joined | RolledBack | Fenced.
Inductive event := Try (same credit : bool) | FailedBefore | Lost
                 | Status (selected final : bool).
Definition step (p : phase) (e : event) :=
  match p, e with
  | Unissued, Try true true => Posted
  | Unissued, Try false _ | Unissued, FailedBefore => RolledBack
  | Posted, Status true true => Joined
  | Posted, Status _ _ | Posted, Lost => Fenced
  | _, _ => p
  end.
Definition reply_ok (p : phase) := match p with Joined => true | _ => false end.
Definition allow_name (p : phase) :=
  match p with Unissued | Posted | Fenced => false | _ => true end.
Theorem stale_plan credit : step Unissued (Try false credit) = RolledBack.
Proof. reflexivity. Qed.
Theorem parked : allow_name Posted = false /\ reply_ok Posted = false.
Proof. split; reflexivity. Qed.
Theorem durable e : reply_ok (step Posted e) = true -> e = Status true true.
Proof. destruct e as [a b | | |a b]; try discriminate. destruct a,b; cbn; intuition discriminate. Qed.
Theorem no_second_attempt e : step Posted e <> Unissued /\ step Posted e <> RolledBack.
Proof. destruct e as [a b | | |a b]; try (split; discriminate). destruct a,b; split; discriminate. Qed.
Definition retire (p : phase) (last opened : bool) := reply_ok p && last && negb opened.
Theorem keep_target p last : retire p last true = false.
Proof. unfold retire. apply andb_false_r. Qed.
Print Assumptions stale_plan.
Print Assumptions durable.
Print Assumptions no_second_attempt.
Print Assumptions keep_target.

From Stdlib Require Import Lia.
Module RenameParents.
(* Bind the backing parent, not the carrier's root alias. Reuse an
   authorization check only on both exact observations. *)
Definition allowed (left right : bool) := left && right.
Theorem must_bind old new : allowed old new = true -> old = true /\ new = true.
Proof. apply andb_true_iff. Qed.
Print Assumptions must_bind.
End RenameParents.

Module RefusedRename.
(* Neither carrier may select an unfunded replacement. Position of an
   older edit is not equivalent to ownership by this rename. *)
Inductive path := Native | Guarded.
Inductive result := Refused | Unsure | Selected.
Record visible := { older : nat; renamed : bool; marker : bool; fenced : bool }.
Definition choose (carrier : path) (funded : bool) (done : result) :=
  match carrier with
  | Native | Guarded => if funded then done else Refused
  end.
Definition finish (pre : nat) (done : result) :=
  match done with
  | Refused => Build_visible pre false false false
  | Unsure => Build_visible pre true false true
  | Selected => Build_visible pre true true false
  end.
Theorem no_unpriced_fallback carrier pre result :
  finish pre (choose carrier false result) = Build_visible pre false false false.
Proof. destruct carrier; reflexivity. Qed.
Theorem preserve_older pre result : older (finish pre result) = pre.
Proof. destruct result; reflexivity. Qed.
Theorem no_provisional_marker pre result : marker (finish pre result) = true -> result = Selected.
Proof. destruct result; simpl; congruence. Qed.
Theorem uncertain_is_fenced pre : fenced (finish pre Unsure) = true.
Proof. reflexivity. Qed.
Print Assumptions no_unpriced_fallback.
Print Assumptions preserve_older.
Print Assumptions no_provisional_marker.
Print Assumptions uncertain_is_fenced.
End RefusedRename.

Module LastLink.
(* Removing a closed victim drops its namespace and metadata bindings
   from the candidate, not its live allocator map. A queued negative
   reference is a nomination and cannot release the old allocation. *)
Inductive state := Live | Candidate | Chosen | MustReopen.
Definition release_allowed s := match s with Chosen => true | _ => false end.
Definition transition s decision :=
  match s, decision with
  | Candidate, RefusedRename.Selected => Chosen
  | Candidate, RefusedRename.Unsure => MustReopen
  | Candidate, RefusedRename.Refused => Live
  | _, _ => s
  end.
Definition withdraw queued_before nominated := negb queued_before && nominated.
Lemma withdraw_only_new proposed : withdraw true proposed = false.
Proof. reflexivity. Qed.
Lemma no_speculative_release d : release_allowed (transition Candidate d) = true -> d = RefusedRename.Selected.
Proof. destruct d; simpl; congruence. Qed.
Lemma refusal_preserves_victim : transition Candidate RefusedRename.Refused = Live.
Proof. reflexivity. Qed.
Print Assumptions withdraw_only_new.
Print Assumptions no_speculative_release.
Print Assumptions refusal_preserves_victim.
End LastLink.

Module RefusalBoundary.
(* Neither an in-memory edit error nor an issuer refusal owns earlier
   operations. Failure to restore the edit or to return the metadata
   permit is not a clean refusal. *)
Inductive stage := Editing | Issuing.
Definition resume (s : stage) (restored released : bool) (old : nat) :=
  match s with Editing | Issuing => if restored && released then Some old else None end.
Theorem earlier_survives s r p old live : resume s r p old = Some live ->
  live = old /\ r = true /\ p = true.
Proof. destruct s,r,p; simpl; intro H; try discriminate; inversion H; auto. Qed.
Print Assumptions earlier_survives.
End RefusalBoundary.

Module PostedOrphan.
(* Only the selected root can make a proposed unlink part of the live
   projection. Neither a stale proposal nor loss can grant cleanup. *)
Definition transfer (p : phase) (was projected : bool) : option bool :=
  match p with
  | Joined => Some projected
  | RolledBack => Some was
  | _ => None
  end.
Theorem selected_victim old :
  transfer (step Posted (Status true true)) old true = Some true /\
  transfer (step Posted Lost) old true = None /\
  transfer (step Unissued FailedBefore) old true = Some old.
Proof. repeat split. Qed.
Theorem no_partial_install old selected final :
  transfer (step Posted (Status selected final)) old true = Some true ->
  selected = true /\ final = true.
Proof. destruct selected, final; cbn; intuition discriminate. Qed.
Print Assumptions selected_victim.
Print Assumptions no_partial_install.
End PostedOrphan.
