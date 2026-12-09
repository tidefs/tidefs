(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lia List.

(* The owner admits the physical record before releasing the lock. A lease
   rules out reuse while held; a valid disjoint append preserves the bytes
   at the admitted address. Publication and fd lifetime are separate. *)
Section Lease.
  Context {Address Bytes : Type}.
  Variable address : Address.
  Definition unchanged (a b : Address -> Bytes) := a address = b address.
  Inductive step : bool -> (Address -> Bytes) -> (Address -> Bytes) -> Prop :=
  | append live a b : unchanged a b -> step live a b
  | reuse a b : step false a b.

  Inductive running : (Address -> Bytes) -> (Address -> Bytes) -> Prop :=
  | idle a : running a a
  | run a b c : step true a b -> running b c -> running a c.

  Theorem admitted_address_preserved a b : running a b -> unchanged a b.
  Proof.
    induction 1 as [a|a b c move rest IH]; [reflexivity|].
    inversion move; subst. unfold unchanged in *. congruence.
  Qed.
End Lease.

(* One atomic word selects the pin state and the physical generation. An
   owner-selected lease is exclusive; detached readers share at most two
   slots. A reuse step requires an empty pin state. *)
Inductive pin_state := Free | One | Two | Exclusive.

Definition acquire_detached (state : pin_state) : option pin_state :=
  match state with Free => Some One | One => Some Two | _ => None end.

Inductive pin_step : (nat * pin_state) -> (nat * pin_state) -> Prop :=
| pin_detached g before after : acquire_detached before = Some after ->
    pin_step (g, before) (g, after)
| pin_exclusive g : pin_step (g, Free) (g, Exclusive)
| drop_one g : pin_step (g, One) (g, Free)
| drop_of_two g : pin_step (g, Two) (g, One)
| drop_exclusive g : pin_step (g, Exclusive) (g, Free)
| advance_generation g : pin_step (g, Free) (S g, Free).

Theorem live_pins_exclude_generation_advance before after :
  pin_step before after -> snd before <> Free -> fst before = fst after.
Proof. destruct 1; simpl; congruence. Qed.

Theorem release_of_one_does_not_allow_reuse g :
  ~ pin_step (g, One) (S g, Free).
Proof.
  intro H. assert (One <> Free) as Occupied by discriminate.
  pose proof (live_pins_exclude_generation_advance _ _ H Occupied) as E.
  simpl in E. lia.
Qed.

Theorem detached_cannot_join_exclusive_or_exceed_two :
  acquire_detached Exclusive = None /\ acquire_detached Two = None.
Proof. now split. Qed.

(* The volume and filesystem consume the same two units, not separate
   budgets. Releasing either reader cannot make the address reusable. *)
Theorem two_shared_readers_keep_generation g :
  pin_step (g, Free) (g, One) /\
  pin_step (g, One) (g, Two) /\
  pin_step (g, Two) (g, One) /\
  (forall after, pin_step (g, One) after -> fst after = g).
Proof.
  split; [apply pin_detached; reflexivity|].
  split; [apply pin_detached; reflexivity|].
  split; [apply drop_of_two|].
  intros after Step. inversion Step; reflexivity.
Qed.

(* A volume plan binds the root's expected digest and the complete span
   length before selecting one address. Edited, unsupported or unpinned reads
   still use the owner, even when a cached mapping exists. *)
Definition admit_volume_span (unedited single pinned digest length : bool) :=
  andb unedited (andb single (andb pinned (andb digest length))).

Theorem volume_span_requires_unedited_exact_lease unedited single pinned digest length :
  admit_volume_span unedited single pinned digest length = true ->
  unedited = true /\ single = true /\ pinned = true /\ digest = true /\ length = true.
Proof. unfold admit_volume_span; now repeat rewrite Bool.andb_true_iff. Qed.

(* A read across two adjacent spans exposes no partial bytes when either
   exact allocation fails verification under the shared generation pin. *)
Definition read_volume_pair {Byte : Type} (adjacent : bool)
    (first second : option (list Byte)) : option (list Byte) :=
  match adjacent, first, second with
  | true, Some a, Some b => Some (a ++ b)
  | _, _, _ => None
  end.

Theorem volume_pair_returns_both_in_order {Byte : Type} adjacent first second (bytes : list Byte) :
  read_volume_pair adjacent first second = Some bytes ->
  exists a b, adjacent = true /\ first = Some a /\ second = Some b /\ bytes = a ++ b.
Proof.
  destruct adjacent, first, second; try discriminate.
  intro H. injection H as <-. do 2 eexists. repeat split.
Qed.
