(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

(* Pages under test: the shared range, a disjoint private page, and an
   untouched guard. Values stand for exact page bytes. The kernel supplies
   shared dirty bytes to the filesystem barrier; private COW bytes never enter
   that stream. The modeled refusal is before publication (no mirror width).
   An uncertain failure after publication is outside this model. *)
Section MappedSync.
Context {Page : Type}.

Record Image := image { shared : Page; private_page : Page; guard : Page }.
Record Mappings := maps { shared_dirty : Page; private_cow : Page }.

Definition msync (can_publish : bool) (old : Image) (m : Mappings)
  : bool * Image :=
  if can_publish
  then (true, image (shared_dirty m) (private_page old) (guard old))
  else (false, old).

(* Owner loss drops both mappings. Reopen reads only the durable image. *)
Definition reopen (barrier : bool * Image) := snd barrier.

Theorem acknowledged_shared_bytes_survive width old m :
  fst (msync width old m) = true ->
  shared (reopen (msync width old m)) = shared_dirty m.
Proof. destruct width; simpl; congruence. Qed.

Theorem private_write_cannot_change_reopen width old new cow other :
  reopen (msync width old (maps new cow)) =
  reopen (msync width old (maps new other)).
Proof. destruct width; reflexivity. Qed.

Theorem private_page_and_guard_are_preserved width old m :
  private_page (reopen (msync width old m)) = private_page old /\
  guard (reopen (msync width old m)) = guard old.
Proof. destruct width; split; reflexivity. Qed.

Theorem insufficient_width_refuses_and_preserves_old_image old m :
  msync false old m = (false, old).
Proof. reflexivity. Qed.
End MappedSync.

Print Assumptions acknowledged_shared_bytes_survive.
Print Assumptions private_write_cannot_change_reopen.
Print Assumptions private_page_and_guard_are_preserved.
Print Assumptions insufficient_width_refuses_and_preserves_old_image.
