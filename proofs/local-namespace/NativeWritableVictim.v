(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.
Require Import NativeReplace NativeDetached.

(* The adapter installs only the confirmed victim pin.  Data edits then
   affect that pin and not the selected namespace of the moved source. *)
Section WritableVictim.
  Context {K Data : Type}.
  Variable name_eq : forall a b : K, {a = b} + {a <> b}.
  Let Graph := K -> option nat.
  Definition live_replacement (old : Graph) from to (r : last_unlink)
      pending budget status (bytes : Data) : option (@state Data Graph) :=
    match install_pin r pending budget status with
    | Some (_, victim) => Some (@view Data Graph (NativeReplace.replace name_eq old from to) (Some (victim, bytes)))
    | None => None
    end.

  Theorem failed_or_pending_rename_has_no_live_pin old from to r pending budget status bytes :
    pending = true \/ status <> Confirmed ->
    live_replacement old from to r pending budget status bytes = None.
  Proof.
    intros [-> | H]; [reflexivity|]. unfold live_replacement, install_pin.
    destruct pending, (room (held_charge r) (pin_charge r) budget), status;
      cbn; try reflexivity; contradiction.
  Qed.

  Theorem detached_edit_keeps_selected_move old from to r budget bytes edited source s :
    from <> to -> old from = Some source -> old to = Some (detached_birth r) ->
    source <> detached_birth r -> live_replacement old from to r false budget Confirmed bytes = Some s ->
    let t := NativeDetached.replace s (detached_birth r) true true edited in
    observe t (detached_birth r) = Some edited /\ observe t source = None /\
    durable (cold t) from = None /\ durable (cold t) to = Some source.
  Proof.
    intros Diff From To Other H. unfold live_replacement, install_pin in H.
    destruct (room (held_charge r) (pin_charge r) budget); cbn in H; try discriminate.
    inversion H; subst s. cbv zeta.
    assert (Seen : observe (@view Data Graph (NativeReplace.replace name_eq old from to)
        (Some (detached_birth r, bytes))) (detached_birth r) = Some bytes).
    { change ((if detached_birth r =? detached_birth r then Some bytes else None) = Some bytes).
      now rewrite Nat.eqb_refl. }
    split.
    - apply same_birth_sees_edit with (old := bytes); exact Seen.
    - split.
      + rewrite different_birth_unchanged by congruence.
        change ((if source =? detached_birth r then Some bytes else None) = None).
        apply Nat.eqb_neq in Other. now rewrite Other.
      + rewrite crash_does_not_restore_pin_edit. cbn [cold evict durable].
        destruct (replace_exact name_eq old from to source (detached_birth r) Diff From To) as (A & B & _). now split.
  Qed.
End WritableVictim.
Print Assumptions failed_or_pending_rename_has_no_live_pin.
Print Assumptions detached_edit_keeps_selected_move.
