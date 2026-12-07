(* A crash keeps the durable projection. Tombstones have no authority over
   another intent generation: before reusing IDs the old append is sealed or
   the writer is refused. Reopen reconstructs from the accepted append prefix.
   Metadata/root and head persistence are abstract successful operations here. *)
From Stdlib Require Import Arith.
Inductive Phase := OldHead | RootCovered | Retired | Cleaning | Sealed | Fenced | NewHead.
Inductive Step : Phase -> Phase -> Prop :=
| PublishRoot : Step OldHead RootCovered
| RetireHead : Step RootCovered Retired
| FirstTombstone : Step Retired Cleaning
| NextTombstone : Step Cleaning Cleaning
| EmptyCleanup : Step Retired Sealed
| SealCleanup : Step Cleaning Sealed
| FailCleanup : Step Cleaning Fenced
| PublishNextHead : Step Sealed NewHead.
Inductive History : Phase -> Phase -> Prop :=
| Here : forall s, History s s
| Later : forall a b c, History a b -> Step b c -> History a c.
Inductive Recovery := ReplayOld | UseRoot | ReplayNew.
Definition recovered (s : Phase) : Recovery :=
  match s with
  | OldHead | RootCovered => ReplayOld
  | Retired | Cleaning | Sealed | Fenced => UseRoot
  | NewHead => ReplayNew
  end.
Theorem tombstone_never_leaves_old_head : forall a b,
  Step a b -> b = Cleaning -> recovered a = UseRoot /\ recovered b = UseRoot.
Proof. intros a b H E; subst b; inversion H; split; reflexivity. Qed.
Theorem cutoff_allows_no_old_head_replay : forall s,
  History Retired s -> recovered s <> ReplayOld.
Proof.
  intros s H; remember Retired as initial eqn:Initial.
  induction H as [a | a b c H IH Hstep].
  - subst a; cbn; congruence.
  - specialize (IH Initial); destruct Hstep; cbn in *; congruence.
Qed.
Theorem new_head_requires_sealed_cleanup : forall a,
  Step a NewHead -> a = Sealed.
Proof. intros a H; inversion H; reflexivity. Qed.
Theorem old_cleanup_cannot_touch_new_ids : forall b, ~ Step NewHead b.
Proof. intros b H; inversion H. Qed.
Lemma terminal_stays_put : forall a b,
  History a b -> (forall c, ~ Step a c) -> b = a.
Proof.
  intros a b H; induction H as [a | a b c H IH Move]; intro Terminal.
  - reflexivity.
  - specialize (IH Terminal); subst b; exfalso; exact (Terminal _ Move).
Qed.
Theorem fault_never_reuses_ids_in_same_owner : forall s,
  History Fenced s -> s = Fenced.
Proof. intros s H; eapply terminal_stays_put; [exact H|]. intros c Cut; inversion Cut. Qed.
Print Assumptions tombstone_never_leaves_old_head.
Print Assumptions cutoff_allows_no_old_head_replay.
Print Assumptions new_head_requires_sealed_cleanup.
Print Assumptions old_cleanup_cannot_touch_new_ids.
Print Assumptions fault_never_reuses_ids_in_same_owner.

(* Retirement publishes only in the same sequenced append log as later
   puts. This model assumes recovery applies that log in increasing order.
   A second, unsequenced tombstone could run after the log and defeat this
   result. Existing sidecars written before this implementation are outside
   this model; this does not prove that the carrier preserves append order. *)
Definition recover_reused_key (cleanup_seq replacement_seq : nat)
    (unsequenced_old_delete : bool) : bool :=
  if unsequenced_old_delete then false else cleanup_seq <? replacement_seq.

Theorem newer_put_survives_sealed_cleanup : forall cleanup_seq replacement_seq,
  cleanup_seq < replacement_seq ->
  recover_reused_key cleanup_seq replacement_seq false = true.
Proof. intros cleanup_seq replacement_seq Order; cbn; now apply Nat.ltb_lt. Qed.

Theorem unsequenced_old_delete_defeats_reuse : forall cleanup_seq replacement_seq,
  recover_reused_key cleanup_seq replacement_seq true = false.
Proof. reflexivity. Qed.

Print Assumptions newer_put_survives_sealed_cleanup.
Print Assumptions unsequenced_old_delete_defeats_reuse.
