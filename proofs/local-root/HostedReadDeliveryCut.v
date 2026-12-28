(* A carrier owns accepted caller bytes independently from clean-cache
   admission. Taking a fresh physical pin is not a requirement for using a
   verified observation, but unavailable evidence cannot establish a cut. *)
From Coq Require Import Bool.

Inductive Rejoin := Waiting | Rebind | Deliver | Refuse.

Definition rejoin (authority evidence same_birth checksum : bool) : Rejoin :=
  if authority then
    if evidence then
      if same_birth then (if checksum then Deliver else Refuse) else Rebind
    else Waiting
  else Refuse.

Definition publish_cache (live accepted binding stamps : bool) : bool :=
  live && accepted && binding && stamps.

Lemma parked_hidden_birth_preserves_observation :
  forall same_birth checksum, rejoin true false same_birth checksum = Waiting.
Proof. reflexivity. Qed.

Lemma same_birth_bad_checksum_is_terminal :
  rejoin true true true false = Refuse.
Proof. reflexivity. Qed.

Lemma proven_reply_needs_no_new_pin :
  rejoin true true true true = Deliver.
Proof. reflexivity. Qed.

Lemma invalidated_accepted_reply_cannot_fill :
  forall live binding, publish_cache live true binding false = false.
Proof. destruct live, binding; reflexivity. Qed.

Lemma lost_authority_rejects_all_rejoins :
  forall evidence same_birth checksum, rejoin false evidence same_birth checksum = Refuse.
Proof. reflexivity. Qed.

Module ReadPredecessor.
From Stdlib Require Import Arith Bool Lia.
Definition record (posted named current retired : bool) (body copy first : nat)
  (disjoint : bool) :=
  posted && negb named && current && negb retired && (body <? copy) && (copy <? first) && disjoint.
Theorem old_only p n c r b k a d : record p n c r b k a d = true -> b < k /\ k < a.
Proof. unfold record. rewrite !andb_true_iff, !Nat.ltb_lt. tauto. Qed.
Theorem no_overlap p n c r b k a : record p n c r b k a false = false.
Proof. unfold record. now rewrite andb_false_r. Qed.
Theorem conflicting p c r b k a d : record p true c r b k a d = false.
Proof. now destruct p. Qed.
Theorem both_edges (parent child : bool) : parent && child = true -> child = true.
Proof. rewrite andb_true_iff. tauto. Qed.
Print Assumptions old_only.
Print Assumptions no_overlap.
Print Assumptions conflicting.
Print Assumptions both_edges.
End ReadPredecessor.

Module VerifiedReturn.
From Stdlib Require Import Bool.
Inductive duty := Member | Checking | Verified | Lost | Released.
Definition returned (status : bool) := if status then Checking else Lost.
Definition checked (ok : bool) := if ok then Verified else Lost.
Definition withdraw (d : duty) :=
  match d with Member => Lost | Checking => Checking | _ => Released end.
Definition usable (d : duty) (current alive : bool) :=
  match d with Verified => current && alive | _ => false end.
Theorem cancellation_not_release : withdraw (returned true) = Checking.
Proof. reflexivity. Qed.
Theorem terminal_alone status current alive : usable (returned status) current alive = false.
Proof. now destruct status. Qed.
Theorem rejoin ok current alive : usable (checked ok) current alive = true ->
  ok = true /\ current = true /\ alive = true.
Proof. now destruct ok, current, alive; simpl; intuition discriminate. Qed.
Theorem no_second_grant d current alive : usable (withdraw d) current alive = false.
Proof. now destruct d. Qed.
Print Assumptions cancellation_not_release.
Print Assumptions terminal_alone.
Print Assumptions rejoin.
Print Assumptions no_second_grant.
End VerifiedReturn.

Module OwnedTransform.
From Stdlib Require Import Bool.
Definition accept (done paid matches live : bool) := done && paid && matches && live.
Definition can_release (running held : bool) := negb running && negb held.
Theorem stale_before_install d p l : accept d p false l = false.
Proof. now destruct d, p. Qed.
Theorem no_unfunded_return d fresh live : accept d false fresh live = false.
Proof. now destruct d. Qed.
Theorem cancellation_not_capacity held : can_release true held = false.
Proof. reflexivity. Qed.
Theorem joined_result_charged running : can_release running true = false.
Proof. now destruct running. Qed.
Print Assumptions stale_before_install.
Print Assumptions no_unfunded_return.
Print Assumptions cancellation_not_capacity.
Print Assumptions joined_result_charged.
End OwnedTransform.

Module TerminalPort.
Inductive Custody := Awaiting | SameSequence | PortBacked | ResultBacked.
Definition transfer (terminal needs_mate paid : bool) :=
  if terminal then if needs_mate then SameSequence else if paid then ResultBacked else PortBacked
  else Awaiting.
Theorem release_is_paid terminal mate paid : transfer terminal mate paid = ResultBacked ->
  terminal = true /\ mate = false /\ paid = true.
Proof. now destruct terminal, mate, paid; simpl; intuition discriminate. Qed.
Theorem held_mate paid : transfer true true paid = SameSequence.
Proof. reflexivity. Qed.
Theorem pressure_keeps_charge : transfer true false false = PortBacked.
Proof. reflexivity. Qed.
Print Assumptions release_is_paid.
Print Assumptions held_mate.
Print Assumptions pressure_keeps_charge.
End TerminalPort.

Module SharedDriver.
From Stdlib Require Import Bool.
Definition drive (live joined : bool) := live || joined.
Definition retain (live joined contended : bool) := drive live joined && contended.
Theorem no_new_leg : drive false false = false.
Proof. reflexivity. Qed.
Theorem independent_joiner : drive false true = true.
Proof. reflexivity. Qed.
Theorem no_repeat live joined : drive live joined = true -> retain live joined true = true.
Proof. unfold retain. intros ->. reflexivity. Qed.
Print Assumptions no_new_leg.
Print Assumptions independent_joiner.
Print Assumptions no_repeat.
End SharedDriver.

(* File replies poll, block requests wait. Both must drive the same
   transfer. A contended index is not another physical read. Only an
   unresolved loan can keep its own member pinned after cancellation. *)
Module PhysicalRead.
Inductive side := First | Second.
Inductive stage := Lent (leg : side) | Verify (leg : side) | Checked (leg : side)
                 | Finished | Failed.
Definition cancel s := match s with Lent leg => Some leg | _ => None end.
Definition adopt s mirror (valid live : bool) (current : option bool) :=
  match s with
  | Checked leg =>
      if valid && live then
        match current with
        | None => s
        | Some false => Failed
        | Some true => match leg, mirror with
                       | First, true => Lent Second
                       | First, false | Second, true => Finished
                       | Second, false => Failed
                       end
        end
      else Failed
  | _ => Failed
  end.
Theorem mate_only_after_checked_primary s m v l w :
  adopt s m v l w = Lent Second ->
  s = Checked First /\ m = true /\ v = true /\ l = true /\ w = Some true.
Proof.
  destruct s as [| |leg| |]; try discriminate.
  destruct leg, m, v, l; destruct w as [[]|]; simpl; intuition discriminate.
Qed.
Theorem mirror_needs_checked_mate s v l w :
  adopt s true v l w = Finished ->
  s = Checked Second /\ v = true /\ l = true /\ w = Some true.
Proof.
  destruct s as [| |leg| |]; try discriminate.
  destruct leg, v, l; destruct w as [[]|]; simpl; intuition discriminate.
Qed.
Theorem contended_is_not_reissue leg m :
  adopt (Checked leg) m true true None = Checked leg.
Proof. reflexivity. Qed.
Theorem abandon_exact_loan s leg : cancel s = Some leg <-> s = Lent leg.
Proof. destruct s; simpl; split; congruence. Qed.
Print Assumptions mate_only_after_checked_primary.
Print Assumptions mirror_needs_checked_mate.
Print Assumptions contended_is_not_reissue.
Print Assumptions abandon_exact_loan.
End PhysicalRead.
