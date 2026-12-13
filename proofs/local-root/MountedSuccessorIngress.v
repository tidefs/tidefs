From Stdlib Require Import List.

(* Before ordinary admission the slot holds two independent prerequisites.
   Cancellation releases custody, not selection. The mounted fixture limits
   this model to one write. It does not model retries or competing mutations. *)
Inductive selection := Before | First | Both.
Inductive slot := Empty | Leased | Ready | Buffered.
Definition state := (selection * slot)%type.

Inductive step : state -> state -> Prop :=
| submit : step (Before, Empty) (Before, Leased)
| prepare : forall s, step (s, Leased) (s, Ready)
| abort_pending : forall s w, (w = Leased \/ w = Ready) -> step (s, w) (s, Empty)
| select_first : forall w, (w = Leased \/ w = Ready) -> step (Before, w) (First, w)
| admit_successor : step (First, Ready) (First, Buffered)
| select_successor : step (First, Buffered) (Both, Empty).

Definition recover (s : state) : bool * bool :=
  match fst s with
  | Before => (false, false)
  | First => (true, false)
  | Both => (true, true)
  end.

Theorem prepare_does_not_change_recovery s :
  recover (s, Leased) = recover (s, Ready).
Proof. reflexivity. Qed.

Theorem either_order_joins_at_the_same_ready_state :
  step (Before, Leased) (Before, Ready) /\ step (Before, Ready) (First, Ready) /\
  step (Before, Leased) (First, Leased) /\ step (First, Leased) (First, Ready).
Proof.
  repeat split.
  - apply prepare.
  - apply select_first; right; reflexivity.
  - apply select_first; left; reflexivity.
  - apply prepare.
Qed.

Theorem admission_requires_both_events old s :
  step old (s, Buffered) -> old = (First, Ready) /\ s = First.
Proof.
  intros H; inversion H; subst; auto.
  match goal with Hshape : Buffered = Leased \/ Buffered = Ready |- _ =>
    destruct Hshape; discriminate
  end.
Qed.

Theorem new_successor_visibility_requires_own_selection old new :
  step old new -> snd (recover old) = false -> snd (recover new) = true ->
  old = (First, Buffered) /\ new = (Both, Empty).
Proof.
  intros H; inversion H; subst; cbn; try discriminate; auto;
    destruct s; discriminate.
Qed.

Print Assumptions prepare_does_not_change_recovery.
Print Assumptions either_order_joins_at_the_same_ready_state.
Print Assumptions admission_requires_both_events.
Print Assumptions new_successor_visibility_requires_own_selection.
