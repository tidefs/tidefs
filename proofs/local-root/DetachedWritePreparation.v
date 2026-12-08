(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* The image token denotes one immutable dirty-buffer allocation, not an
   inode revision that might be reused following rollback. The policy token
   denotes the codec inputs; the base is the selected empty-file version. *)
Record image_stamp := Stamp {
  incarnation : nat;
  inode : nat;
  base : nat;
  version : nat;
  buffer_token : nat;
  policy : nat;
}.

Definition stamp_eq (a b : image_stamp) : {a = b} + {a <> b}.
Proof. decide equality; apply Nat.eq_dec. Defined.

Section Preparation.
Context {Payload : Type}.
Variable encode : image_stamp -> Payload.

Definition root := nat -> option Payload.

(* A ready image has no Pool root, placement reservation, or receipt to
   replay. Only a later, serialized publication can change the root. *)
Record ready_image := Ready {
  captured : image_stamp;
  payload : Payload;
}.

Definition prepare captured := Ready captured (encode captured).

Definition publish (ready : ready_image) (current : image_stamp)
    (sealed : bool) (prior : root) : root :=
  if stamp_eq ready.(captured) current then
    if sealed then
      fun dataset => if Nat.eqb dataset current.(incarnation)
        then Some ready.(payload) else prior dataset
    else prior
  else prior.

Theorem stale_image_cannot_publish captured current sealed prior :
  captured <> current -> publish (prepare captured) current sealed prior = prior.
Proof. intros. unfold publish, prepare; cbn. destruct (stamp_eq captured current); congruence. Qed.

Theorem no_ack_from_preparation_or_failed_seal captured current prior :
  publish (prepare captured) current false prior = prior.
Proof. unfold publish, prepare; cbn. now destruct (stamp_eq captured current). Qed.

Theorem ready_write_composes_with_latest_disjoint_root captured sealed prior dataset :
  dataset <> captured.(incarnation) ->
  publish (prepare captured) captured sealed prior dataset = prior dataset.
Proof.
  intro H. unfold publish, prepare; cbn. destruct (stamp_eq captured captured); [|congruence].
  destruct sealed; [|reflexivity]. apply Nat.eqb_neq in H. now rewrite H.
Qed.
End Preparation.
