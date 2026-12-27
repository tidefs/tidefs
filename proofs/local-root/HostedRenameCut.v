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

(* The first derivative orphan row is written only after selecting the
   new namespace. Reserve the Data pair and a placement generation before
   opening a successor. A concurrent disjoint batch can need three more
   generations but cannot consume this one. *)
From Stdlib Require Import Lia.
Module OrphanTail.
Definition admitted (free old suffix younger : nat) :=
  old + suffix <= free /\ younger <= free - old - suffix.
Theorem suffix_remains free old suffix younger :
  admitted free old suffix younger -> old + younger + suffix <= free.
Proof. unfold admitted; lia. Qed.
Theorem receipt_remains (left checkpoint peer : nat) :
  checkpoint + 4 <= left -> peer <= 3 -> checkpoint + peer + 1 <= left.
Proof. lia. Qed.
Definition acknowledge (root indexed barrier : bool) := root && indexed && barrier.
Theorem needs_marker root barrier : acknowledge root false barrier = false.
Proof. destruct root; reflexivity. Qed.
Print Assumptions suffix_remains.
Print Assumptions receipt_remains.
Print Assumptions needs_marker.
End OrphanTail.

Module RenameParents.
(* Bind the backing parent, not the carrier's root alias. Reuse an
   authorization check only on both exact observations. *)
Definition allowed (left right : bool) := left && right.
Theorem must_bind old new : allowed old new = true -> old = true /\ new = true.
Proof. apply andb_true_iff. Qed.
Print Assumptions must_bind.
End RenameParents.

Module RefusedRename.
(* Neither carrier may spend a fresh orphan's tail. Position of an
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
(* The only operation between canonical join and marker post is a
   verification of the selected typed root against the original edit.
   No release or second selection can steal a parked marker. *)
Inductive stage := PendingRoot | Marker | Receipt | Complete | Fenced.
Inductive event := RootReadback (exact : bool) | MarkerDurable | PairDurable | Lost.
Definition step s e :=
  match s,e with
  | PendingRoot, RootReadback true => Marker
  | Marker, MarkerDurable => Receipt
  | Receipt, PairDurable => Complete
  | _, _ => Fenced
  end.
Lemma ordered a b c : step (step (step PendingRoot a) b) c = Complete ->
  a = RootReadback true /\ b = MarkerDurable /\ c = PairDurable.
Proof. destruct a as [exact | | |], b, c; try destruct exact; simpl; intro H; try discriminate; auto. Qed.
Lemma no_late_retry s e : step (step s Lost) e = Fenced.
Proof. destruct s,e; reflexivity. Qed.
Print Assumptions ordered.
Print Assumptions no_late_retry.
End PostedOrphan.
