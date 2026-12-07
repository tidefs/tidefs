(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.

(* Entries denote exact key + bytes, including deterministic manifest pages.
   The same exclusive writer owns the staging set, Pool barrier and root
   publication. The Pool contract guarantees receipt-backed exact readback on
   success, including retries. We do not model checksum collisions, media or
   decoding; authentication checks record those premises in the caller. *)
Section Publication.
Context {entry : Type}.
Variables (staged predecessor successor : list entry).

Definition covered := forall e, In e successor -> In e predecessor \/ In e staged.
Definition readable (placed : list entry) := forall e, In e staged -> In e placed.

Inductive seal_result (placed : list entry) : Type :=
| Failed
| Sealed (readback : readable placed).

Definition authorize placed (valid : option covered) (seal : seal_result placed) : option (list entry) :=
  match valid, seal with Some _, Sealed _ _ => Some successor | _, _ => None end.

Theorem no_publication_without_exact_readback placed valid published :
  authorize placed valid (Failed placed) <> Some published.
Proof. destruct valid; discriminate. Qed.

Theorem no_publication_for_uncovered_successor placed seal published :
  authorize placed None seal <> Some published.
Proof. destruct seal; discriminate. Qed.

Theorem published_successor_uses_prior_or_readback placed valid seal published :
  authorize placed valid seal = Some published ->
  forall e, In e published -> In e predecessor \/ In e placed.
Proof.
  destruct valid as [Coverage|], seal as [|Readback]; try discriminate.
  cbn. intros Result e Present. injection Result as E. subst published.
  destruct (Coverage e Present) as [Prior|New]; [now left|right; now apply Readback].
Qed.
End Publication.
