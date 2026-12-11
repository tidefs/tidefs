(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

Section Retirement.
Context {Key Root : Type}.
Variable reaches : Root -> Key -> bool.

Definition held (pins : list Root) (key : Key) : bool :=
  existsb (fun root => reaches root key) pins.

Inductive decision := Retain | Park | Delete.

(* Durable catalog reachability takes precedence, as releasing that root can
   nominate the key again. A transient pin is different: park without consuming
   the key. A restart loses process-local handles but not the durable cursor. *)
Definition step (catalog : Key -> bool) (pins : list Root) (key : Key) :=
  if catalog key then Retain else if held pins key then Park else Delete.

Definition tail_after_step catalog pins (plan : list Key) : list Key :=
  match plan with
  | [] => []
  | key :: rest => match step catalog pins key with
                   | Park => plan
                   | _ => rest
                   end
  end.

Theorem deleting_excludes_every_root catalog pins key :
  step catalog pins key = Delete ->
  catalog key = false /\ forall root, In root pins -> reaches root key = false.
Proof.
  unfold step. destruct (catalog key); try discriminate.
  destruct (held pins key) eqn:H; try discriminate.
  intros _. split; [reflexivity|]. intros root Pin.
  destruct (reaches root key) eqn:R; [|reflexivity].
  assert (held pins key = true).
  { apply existsb_exists. now exists root. }
  congruence.
Qed.

Theorem parked_key_remains_owned catalog pins key rest root :
  catalog key = false -> In root pins -> reaches root key = true ->
  tail_after_step catalog pins (key :: rest) = key :: rest.
Proof.
  intros C Pin R. simpl. unfold step. rewrite C.
  assert (held pins key = true).
  { apply existsb_exists. now exists root. }
  now rewrite H.
Qed.

Theorem last_pin_closed_allows_retry catalog key :
  catalog key = false -> step catalog [] key = Delete.
Proof. intro C. unfold step. now rewrite C. Qed.

(* An idle turn is not permission to spend an outstanding foreground claim.
   A partial protection scan or lost authority authorizes no deletion. *)
Definition idle_step (ready funded complete : bool) catalog pins key :=
  if ready && funded && complete then step catalog pins key else Park.

Theorem idle_delete_needs_clean_exact_authority ready funded complete catalog pins key :
  idle_step ready funded complete catalog pins key = Delete ->
  ready = true /\ funded = true /\ complete = true /\
  catalog key = false /\ forall root, In root pins -> reaches root key = false.
Proof.
  unfold idle_step. destruct ready, funded, complete; simpl; try discriminate.
  intros D. repeat split; try reflexivity;
    now apply deleting_excludes_every_root in D.
Qed.

Theorem idle_after_claim_settles catalog key :
  catalog key = false ->
  idle_step true false true catalog [] key = Park /\
  idle_step true true true catalog [] key = Delete.
Proof. intro C. split; [reflexivity | now apply last_pin_closed_allows_retry]. Qed.

(* The handle's own pin switches only if publication returned success. The
   caller holds exclusive authority during publication and pin advancement. *)
Definition pin_after_flush (committed : bool) (old new : Root) : Root :=
  if committed then new else old.

Theorem failed_flush_keeps_pin old new : pin_after_flush false old new = old.
Proof. reflexivity. Qed.

Theorem successful_flush_advances_pin old new : pin_after_flush true old new = new.
Proof. reflexivity. Qed.
End Retirement.
