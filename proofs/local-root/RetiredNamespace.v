(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Require Import DatasetSelection.
Import ListNotations.
(* Inputs are from the same verified catalog, after floor and digest checks.
   Row decoding, history, file authentication, and lock custody are separate. *)
Section Projection.
Context {Id F V:Type}.
Variable live : Id -> option(row F V).
Variable retired : Id -> bool.
Definition open_view id := if retired id then ([],Refuse Missing) else mount View (option_map for_filesystem (live id)).
Theorem exact_reader id fs : open_view id=([ExposeReader],Allow fs) <-> retired id=false /\ live id=Some(Filesystem false fs).
Proof. unfold open_view;destruct (retired id), (live id) as [[[] a|v]|];cbn;intuition congruence. Qed.
Theorem retired_never_exposed id : retired id=true -> open_view id=([],Refuse Missing).
Proof. intro H;unfold open_view;rewrite H;reflexivity. Qed.
Theorem no_takeover id : ~In StartTakeover (fst(open_view id)).
Proof. unfold open_view;destruct (retired id),(live id) as [[[] a|v]|];cbn;intuition congruence. Qed.
End Projection.
