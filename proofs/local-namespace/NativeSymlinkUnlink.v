(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool Lia.

(* This extends NativeUnlink's namespace argument with an immutable target
   pin. The abstract file identity is never reused; a kernel inode ref
   holds the pin until eviction. No detached bytes are persisted. *)
Section LastSymlink.
  Context {Bytes : Type}.
  Definition pin := option (nat * Bytes).
  Definition read_pin (held : pin) (identity : nat) (live : bool) :=
    if live then
      match held with
      | Some (owner, bytes) => if Nat.eqb identity owner then Some bytes else None
      | None => None
      end
    else None.
  Definition install (verified sealed : bool) (identity : nat) (bytes : Bytes) : pin :=
    if verified && sealed then Some (identity, bytes) else None.
  Theorem pin_only_after_exact_publication verified sealed identity bytes :
    install verified sealed identity bytes = Some (identity, bytes) ->
    verified = true /\ sealed = true.
  Proof. destruct verified, sealed; cbn; intros H; try discriminate H; auto. Qed.
  Theorem last_link_handle_preserves_raw_target identity (bytes : Bytes) :
    read_pin (install true true identity bytes) identity true = Some bytes.
  Proof. simpl. now rewrite Nat.eqb_refl. Qed.
  Theorem displaced_target_is_not_a_name_or_other_inode owner other (bytes : Bytes) :
    owner <> other -> read_pin (install true true owner bytes) other true = None.
  Proof. intros D; simpl. assert (E : (other =? owner) = false) by (apply Nat.eqb_neq; congruence). rewrite E. reflexivity. Qed.
  Theorem fence_hides_pin (held : pin) identity : read_pin held identity false = None.
  Proof. reflexivity. Qed.
  Theorem cold_or_evicted_has_no_pin identity : read_pin None identity true = None.
  Proof. reflexivity. Qed.
End LastSymlink.

Theorem no_double_debit prior size : size <= prior -> (prior - size) + size = prior.
Proof. lia. Qed.

Print Assumptions pin_only_after_exact_publication.
Print Assumptions last_link_handle_preserves_raw_target.
Print Assumptions displaced_target_is_not_a_name_or_other_inode.
Print Assumptions fence_hides_pin.
Print Assumptions cold_or_evicted_has_no_pin.
Print Assumptions no_double_debit.
