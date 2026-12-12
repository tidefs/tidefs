(* Mounted publication owns the phase transition. The FS replay/undo and
   durability rules decide the outcome; restoring scheduling never chooses a
   root or makes tentative I/O durable. Exact contents/counters and the old
   phase snapshot are supplied by the mounted owner, not inferred from errno. *)
From Stdlib Require Import Arith.

Inductive phase := Open | Quiesce | Sync.
Record scheduling := Schedule {
  current_phase : phase;
  phase_started : nat;
  quiesce_trigger : option nat;
  backpressure : bool
}.
Record owner := Owner {
  schedule : scheduling;
  group_id : nat;
  committed_through : nat;
  pending_work : nat;
  fenced : bool
}.
Inductive outcome := RefusedBeforeRoot | Uncertain | FailedAfterRoot | Completed.

Definition finish (old_schedule : scheduling) (current : owner)
                  (observed : outcome) : owner :=
  match observed with
  | RefusedBeforeRoot =>
      if fenced current then current
      else Owner old_schedule (group_id current) (committed_through current)
                 (pending_work current) false
  | Uncertain | FailedAfterRoot =>
      Owner (schedule current) (group_id current) (committed_through current)
            (pending_work current) true
  | Completed => current
  end.

Definition can_schedule (s : owner) : Prop :=
  fenced s = false /\ current_phase (schedule s) = Open.

Lemma pre_root_refusal_restores_exact_schedule : forall old s,
  fenced s = false -> schedule (finish old s RefusedBeforeRoot) = old.
Proof. intros old s H. unfold finish. rewrite H. reflexivity. Qed.

Lemma pre_root_refusal_does_not_consume_or_notify : forall old s,
  let after := finish old s RefusedBeforeRoot in
  group_id after = group_id s /\
  committed_through after = committed_through s /\
  pending_work after = pending_work s.
Proof. intros old s. unfold finish. destruct (fenced s); repeat split. Qed.

Lemma open_owner_can_retry_after_clean_refusal : forall old s,
  fenced s = false -> current_phase old = Open ->
  can_schedule (finish old s RefusedBeforeRoot).
Proof. intros old s H P. unfold can_schedule, finish. rewrite H. simpl. auto. Qed.

Lemma uncertainty_and_late_errors_never_rewind_or_enable_retry : forall old s,
  forall result : outcome, result = Uncertain \/ result = FailedAfterRoot ->
  schedule (finish old s result) = schedule s /\
  ~ can_schedule (finish old s result).
Proof. intros old s result [H | H]; subst result; split.
  - reflexivity.
  - intros [H _]; discriminate.
  - reflexivity.
  - intros [H _]; discriminate. Qed.

Lemma success_and_already_fenced_refusal_preserve_returned_authority : forall old s,
  finish old s Completed = s /\
  (fenced s = true -> finish old s RefusedBeforeRoot = s).
Proof. intros old s. split. - reflexivity. - intro H. unfold finish. now rewrite H. Qed.

Print Assumptions pre_root_refusal_restores_exact_schedule.
Print Assumptions pre_root_refusal_does_not_consume_or_notify.
Print Assumptions open_owner_can_retry_after_clean_refusal.
Print Assumptions uncertainty_and_late_errors_never_rewind_or_enable_retry.
Print Assumptions success_and_already_fenced_refusal_preserve_returned_authority.
