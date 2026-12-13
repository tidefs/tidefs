From Stdlib Require Import List.
Import ListNotations.

(* The mount keeps a single successor request outside the Pool. A completed
   worker result changes only the request slot, not the recovery image. *)
Inductive slot := Empty | Leased | Ready | Buffered.
Inductive selection := Before | First | Both.
Definition state := (selection * slot)%type.

Inductive step : state -> state -> Prop :=
| submit : step (Before, Empty) (Before, Leased)
| prepare : step (Before, Leased) (Before, Ready)
| abort_pending : forall s, step (Before, s) (Before, Empty)
| select_first : step (Before, Ready) (First, Ready)
| admit_successor : step (First, Ready) (First, Buffered)
| select_successor : step (First, Buffered) (Both, Empty).

Definition recover (s : state) : bool * bool :=
  match fst s with
  | Before => (false, false)
  | First => (true, false)
  | Both => (true, true)
  end.

Theorem prepare_does_not_change_recovery start finish :
  step (Before, start) (Before, finish) ->
  recover (Before, start) = recover (Before, finish).
Proof. reflexivity. Qed.

Theorem new_successor_visibility_requires_own_selection old new :
  step old new -> snd (recover old) = false -> snd (recover new) = true ->
  old = (First, Buffered) /\ new = (Both, Empty).
Proof. intros H; inversion H; subst; cbn; try discriminate; auto. Qed.

Print Assumptions prepare_does_not_change_recovery.
Print Assumptions new_successor_visibility_requires_own_selection.
