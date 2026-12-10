(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.

(* The verified layout token names the full layout, not a projected window.
   Guard continuity includes the owner, dataset, inode, and current mapping.
   Neither cached bytes nor equal offsets establish continuity. *)
Section Read.
  Context {Layout Reply : Type}.
  Variable read_selected : Layout -> Reply.

  Definition guarded_fallback (same_guard : bool) (loaded current : Layout) :=
    read_selected (if same_guard then loaded else current).

  Theorem fallback_matches_a_fresh_read held loaded current :
    (held = true -> loaded = current) ->
    guarded_fallback held loaded current = read_selected current.
  Proof. destruct held; simpl; auto. intros Equal. now rewrite Equal. Qed.

  Theorem fallback_after_unlock_ignores_the_prior_layout loaded current :
    guarded_fallback false loaded current = read_selected current.
  Proof. reflexivity. Qed.
End Read.

Section Write.
  Context {Layout : Type}.

  (* Match the mount's dirty image, the immutable version and its exact
     live payload/receipt birth. A changed birth takes the guarded read. *)
  Definition seal_predecessor current_image same_version same_birth checked (loaded fresh : Layout) :=
    if (current_image && same_version && same_birth && checked)%bool then loaded else fresh.

  Theorem retained_write_layout_matches_a_fresh_read current_image version birth checked loaded fresh :
    (current_image = true -> version = true -> birth = true -> checked = true -> loaded = fresh) ->
    seal_predecessor current_image version birth checked loaded fresh = fresh.
  Proof. destruct current_image, version, birth, checked; cbn; auto. Qed.

  Theorem retired_write_layout_takes_guarded_read image version checked loaded fresh :
    seal_predecessor image version false checked loaded fresh = fresh.
  Proof. destruct image, version; reflexivity. Qed.

  Theorem unread_write_layout_takes_guarded_read image version birth loaded fresh :
    seal_predecessor image version birth false loaded fresh = fresh.
  Proof. destruct image, version, birth; reflexivity. Qed.
End Write.
