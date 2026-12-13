(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool Arith.

(* One exclusive owner. Keys and values denote exact framed record identities
   and bytes. The base is already admitted; proposed puts cannot shadow it.
   No read-back certificate is produced for an uncertain lower write. *)
Definition records := nat -> option nat.
Definition overlay (base puts : records) : records := fun k =>
  match puts k with Some v => Some v | None => base k end.
Definition vacant (base puts : records) :=
  forall k v, puts k = Some v -> base k = None.
Definition bindings (base puts next : records) :=
  (forall k v, puts k = Some v -> next k = Some v) /\
  (forall k, puts k = None -> next k = base k).

Theorem untouched_record base puts k :
  puts k = None -> overlay base puts k = base k.
Proof. unfold overlay; now intros ->. Qed.

Theorem staged_records_are_new base puts k v :
  vacant base puts -> puts k = Some v ->
  base k = None /\ overlay base puts k = Some v.
Proof. intros H E; split; [eauto|]. unfold overlay; now rewrite E. Qed.

Theorem readback_agrees base puts next :
  bindings base puts next -> forall k, next k = overlay base puts k.
Proof.
  intros [new old] k. unfold overlay. destruct (puts k) as [v|] eqn:E;
  [now apply new|now apply old].
Qed.

(* The lower publisher confirms all bindings before returning its exact
   cursor. A full graph check over that returned index can still refuse. *)
Definition accepts (check : records -> bool) (r : records) := check r = true.
Theorem checked_handoff (check : records -> bool) base puts index cold :
  bindings base puts index -> bindings base puts cold ->
  (forall a b, (forall k, a k = b k) -> check a = check b) ->
  accepts check index -> accepts check cold.
Proof.
  intros Hi Hc ext E. unfold accepts in *. rewrite <- E. apply ext.
  intro k. rewrite (readback_agrees _ _ _ Hi k), (readback_agrees _ _ _ Hc k).
  reflexivity.
Qed.

Record view := { dataset : nat; root : nat; stop : nat }.
Inductive completion := BeforeWrite | Uncertain | SuccessorRefused | VerifiedSuccessor.
Definition deliver (old candidate : view) (result : completion) : option view :=
  match result with
  | BeforeWrite => Some old
  | Uncertain => None
  | SuccessorRefused => None
  | VerifiedSuccessor => Some candidate
  end.

Theorem publication_changes_view_and_cursor_together old candidate result delivered :
  deliver old candidate result = Some delivered ->
  delivered = old \/ (result = VerifiedSuccessor /\ delivered = candidate).
Proof. destruct result; simpl; intros E; inversion E; auto. Qed.

Theorem uncertain_has_no_live_view old candidate : deliver old candidate Uncertain = None.
Proof. reflexivity. Qed.

Print Assumptions untouched_record.
Print Assumptions staged_records_are_new.
Print Assumptions readback_agrees.
Print Assumptions checked_handoff.
Print Assumptions publication_changes_view_and_cursor_together.
Print Assumptions uncertain_has_no_live_view.
