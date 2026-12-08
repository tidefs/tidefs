(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

Section Custody.
  Context {handle : Type}.
  Variable preflight : list handle -> bool.

  (* Preflight borrows copies of the retained file descriptions. Only success
     returns the original roster for the normal writable scan. *)
  Definition admitted held := if preflight held then Some held else None.

  Theorem activation_uses_the_preflight_roster held activated :
    admitted held = Some activated -> preflight held = true /\ activated = held.
  Proof. unfold admitted. destruct (preflight held); [intros [= ->]; auto | discriminate]. Qed.

  Theorem preflight_refusal_returns_no_writable_roster held :
    preflight held = false -> admitted held = None.
  Proof. unfold admitted. intros Failed. now rewrite Failed. Qed.
End Custody.
