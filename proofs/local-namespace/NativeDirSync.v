(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith.

(* The ordinary mount serializes the syscall with the mutation publisher.
   Nat abstracts versions of recoverable namespace roots, not file data.
   Only a completed namespace publication advances the visible floor;
   a failed or uncertain publication fences the writer. *)
Inductive view := Reader (stable : nat) | Writer (stable : nat)
                | Fenced (last_ack : nat).
Inductive publication := Confirmed (stable : nat) | Uncertain.
Inductive reply := Synced (namespace_floor : nat) | IoError.
Definition publish (s : view) (p : publication) : view :=
  match s, p with
  | Writer _, Confirmed n => Writer n
  | Writer n, Uncertain => Fenced n
  | _, _ => s
  end.
Definition dirsync (s : view) : view * reply :=
  (s, match s with
      | Reader n | Writer n => Synced n
      | Fenced _ => IoError
      end).

Theorem native_dirsync_needs_no_publication s : fst (dirsync s) = s.
Proof. reflexivity. Qed.

Theorem native_dirsync_names_exact_acked_floor old n :
  dirsync (publish (Writer old) (Confirmed n)) = (Writer n, Synced n).
Proof. reflexivity. Qed.

Theorem native_dirsync_cannot_acknowledge_fenced old p :
  dirsync (publish (publish (Writer old) Uncertain) p) = (Fenced old, IoError).
Proof. reflexivity. Qed.

Theorem native_dirsync_is_readonly_noop n :
  dirsync (Reader n) = (Reader n, Synced n).
Proof. reflexivity. Qed.
