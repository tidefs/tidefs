(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

(* Authentication of the manifest and equality of the staged bytes are
   boundary inputs; this model does not prove cryptography or Nix import. *)
Definition may_import (signature revision archive roots closure : bool) :=
  signature && revision && archive && roots && closure.

Theorem import_requires_all : forall s r a p c,
  may_import s r a p c = true ->
  s = true /\ r = true /\ a = true /\ p = true /\ c = true.
Proof. intros [] [] [] [] []; simpl; intuition discriminate. Qed.

Theorem bad_signature_never_imports : forall r a p c,
  may_import false r a p c = false.
Proof. reflexivity. Qed.

From Coq Require Import Arith.PeanoNat.

(* The authenticated boot image supplies the release. None means that its
   release could not be decoded. Exact paths mean the two installed modules
   resolve to those packages' files under that release, not to other roots.
   The observed release and vermagic strings are represented by identities;
   this does not prove the byte parsers, kernel ABI, or module loading. *)
Definition may_start_recovery
    (authenticated verified exact_vfs exact_block : bool)
    (boot_release vfs_release block_release : option nat) : bool :=
  match boot_release, vfs_release, block_release with
  | Some boot, Some vfs, Some block =>
      authenticated && verified && exact_vfs && exact_block &&
      Nat.eqb boot vfs && Nat.eqb boot block
  | _, _, _ => false
  end.

Theorem recovery_requires_one_release_and_both_exact_paths :
  forall a c v b boot vr br,
  may_start_recovery a c v b boot vr br = true ->
  a = true /\ c = true /\ v = true /\ b = true /\
  exists release, boot = Some release /\ vr = Some release /\ br = Some release.
Proof.
  intros a c v b [boot|] [vr|] [br|]; try discriminate.
  unfold may_start_recovery.
  repeat rewrite andb_true_iff.
  intros [[[[[Ha Hc] Hv] Hb] Hvr] Hbr].
  apply Nat.eqb_eq in Hvr, Hbr. subst vr br.
  repeat split; try assumption. now exists boot.
Qed.

Theorem matching_release_can_start_recovery : forall release,
  may_start_recovery true true true true
    (Some release) (Some release) (Some release) = true.
Proof. intros; simpl. now rewrite Nat.eqb_refl. Qed.

Theorem unknown_boot_release_refuses_recovery : forall a c v b vr br,
  may_start_recovery a c v b None vr br = false.
Proof. reflexivity. Qed.

Theorem mixed_release_refuses_recovery : forall boot vr br,
  boot <> vr \/ boot <> br ->
  may_start_recovery true true true true (Some boot) (Some vr) (Some br) = false.
Proof.
  intros boot vr br mismatch.
  destruct (may_start_recovery true true true true (Some boot) (Some vr) (Some br))
    eqn:admit; [|reflexivity].
  apply recovery_requires_one_release_and_both_exact_paths in admit.
  destruct admit as [_ [_ [_ [_ [release [Hboot [Hv Hb]]]]]]].
  inversion Hboot; inversion Hv; inversion Hb; subst. tauto.
Qed.
