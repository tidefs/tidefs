(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String.

(* The caller has already checked the full command against the registered slot.
   The producer alone can construct a LocalReceipt, after sync and exact
   readback. The sealed image does not change between preparation and Join. *)
Definition select {B D R} (confirm : B -> D -> R) (binding : B) (digest : D) :=
  confirm binding digest.

Section Join.
Context {Binding Image Digest : Type}.
Variable equal : forall x y : Binding, {x = y} + {x <> y}.
Variables (digest_of : Binding -> Digest) (hash : Image -> Digest).
Definition confirmed (slot : Binding) (receipt : option Binding) :=
  select (fun b value => match receipt with
                        | Some r => if equal r b then Some value else None
                        | None => None
                        end) slot (digest_of slot).

Theorem confirmed_exact slot receipt digest :
  confirmed slot receipt = Some digest <->
  receipt = Some slot /\ digest = digest_of slot.
Proof.
  unfold confirmed, select. destruct receipt as [r|]; [|intuition discriminate].
  destruct (equal r slot) as [->|ne]; split; intros H.
  - now injection H as <-.
  - now destruct H as [_ ->].
  - discriminate.
  - destruct H as [H _]. now injection H.
Qed.

Theorem agrees_with_sealed_image slot image receipt digest :
  hash image = digest_of slot ->
  confirmed slot receipt = Some digest -> digest = hash image.
Proof. intros H C. apply confirmed_exact in C as [_ ->]. symmetry; exact H. Qed.
End Join.

Local Open Scope string_scope.
Definition code := "{ " ++ select (fun b next =>
  "confirmation.require_binding(&" ++ b ++ ")?; " ++ next)
  "slot.submitted" "slot.submitted.placement.frame.digest" ++ " }".
Redirect "software-join-digest" Eval vm_compute in code.
