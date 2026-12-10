From Stdlib Require Import Arith Bool Lia.

Definition select_maps {A : Type} (touched : nat -> bool)
    (before candidate : nat -> A) (accepted : bool) (i : nat) : A :=
  if accepted && touched i then candidate i else before i.

Theorem untouched_maps_preserved : forall A touched (before candidate : nat -> A) ok i,
  touched i = false -> select_maps touched before candidate ok i = before i.
Proof. intros. unfold select_maps. rewrite H. now destruct ok. Qed.

Theorem refusal_keeps_every_map : forall A touched (before candidate : nat -> A) i,
  select_maps touched before candidate false i = before i.
Proof. reflexivity. Qed.

Theorem floor_protects_untouched_locator : forall old_start old_len floor new_start new_len,
  old_start + old_len <= floor -> floor <= new_start ->
  forall p, old_start <= p < old_start + old_len ->
    ~ (new_start <= p < new_start + new_len).
Proof. intros. lia. Qed.

Print Assumptions untouched_maps_preserved.
Print Assumptions refusal_keeps_every_map.
Print Assumptions floor_protects_untouched_locator.
