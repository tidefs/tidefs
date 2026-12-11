(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.

Section RecordDigests.
  Context {byte digest domain : Type}.
  Variable hash : domain -> list byte -> digest.
  Variable encode : digest -> list byte.
  Variable eq_digest : digest -> digest -> bool.

  (* A hash state models the exact domain and bytes supplied so far. The
     implementation relies on BLAKE3 Hasher::clone preserving that state. *)
  Definition update (s : domain * list byte) (data : list byte) :=
    (fst s, snd s ++ data).
  Definition finish (s : domain * list byte) := hash (fst s) (snd s).

  Definition separate d prefix payload framing_head framing_tail :=
    let p := hash d (prefix ++ payload) in
    (p, hash d (prefix ++ encode p ++ framing_head ++ payload ++ framing_tail)).

  Definition shared d prefix payload framing_head framing_tail :=
    let s := update (d, []) prefix in
    let p := finish (update s payload) in
    let r := update (update (update (update s (encode p)) framing_head) payload) framing_tail in
    (p, finish r).

  Theorem shared_prefix_keeps_both_digests d prefix payload framing_head framing_tail :
    shared d prefix payload framing_head framing_tail =
    separate d prefix payload framing_head framing_tail.
  Proof. unfold shared, separate, update, finish; simpl. now repeat rewrite <- app_assoc. Qed.

  Inductive decision := PayloadMismatch | RecordMismatch | Exact.
  Definition verify wanted actual :=
    if eq_digest (fst wanted) (fst actual) then
      if eq_digest (snd wanted) (snd actual) then Exact else RecordMismatch
    else PayloadMismatch.

  Theorem shared_prefix_preserves_refusal wanted d prefix payload framing_head framing_tail :
    verify wanted (shared d prefix payload framing_head framing_tail) =
    verify wanted (separate d prefix payload framing_head framing_tail).
  Proof. now rewrite shared_prefix_keeps_both_digests. Qed.
End RecordDigests.
