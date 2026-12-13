(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* One already-admitted file image. The credit covers the dirty image, and
   is not owned by the handle. Select below abstracts verified final sync;
   the model does not assert that member writes supply that evidence. *)
Record file := File {
  selected : nat;
  pending : option (nat * nat);
  fenced : bool;
}.

Definition recover f := selected f.
Definition visible f := match pending f with Some (v, _) => v | None => selected f end.
Definition credit f := match pending f with Some (_, n) => n | None => 0 end.
Definition close (eligible : bool) f :=
  match eligible, fenced f, pending f with
  | true, false, Some _ => Some f
  | _, _, _ => None  (* trial declined; normal close still owns the request *)
  end.

Definition sync (verified : bool) f :=
  match fenced f, verified, pending f with
  | true, _, _ => (false, f)
  | false, false, _ => (false, File (selected f) (pending f) true)
  | false, true, Some (v, _) => (true, File v None false)
  | false, true, None => (true, f)
  end.

Theorem retained_close_preserves_the_live_image_credit_and_selected_root e f g :
  close e f = Some g -> visible g = visible f /\ credit g = credit f /\ recover g = recover f.
Proof. destruct f as [v [[w n]|] bad], e, bad; cbn; intros H; inversion H; auto. Qed.

Theorem failed_barrier_cannot_publish_or_release_credit f :
  let '(ack, g) := sync false f in
  ack = false /\ recover g = recover f /\ credit g = credit f /\ fenced g = true.
Proof. destruct f as [v [[w n]|] bad], bad; cbn; auto. Qed.

Theorem fenced_retry_cannot_ack verified f :
  fenced f = true -> sync verified f = (false, f).
Proof. intro H. unfold sync. now rewrite H. Qed.

Theorem verified_sync_covers_exact_live_bytes f g :
  sync true f = (true, g) -> recover g = visible f /\ credit g = 0.
Proof. destruct f as [v [[w n]|] bad], bad; cbn; intros H; inversion H; auto. Qed.

Print Assumptions retained_close_preserves_the_live_image_credit_and_selected_root.
Print Assumptions failed_barrier_cannot_publish_or_release_credit.
Print Assumptions fenced_retry_cannot_ack.
Print Assumptions verified_sync_covers_exact_live_bytes.
