(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
Inductive mode := Reader | Writer.
Inductive op := Read | Write | Flush | Trim | Zero | Resize.
Definition writable m := match m with Reader=>false | Writer=>true end.
Definition read_only m := negb (writable m).
Definition admit m o := match o with Read=>true | _=>writable m end.
Definition effects m o := if admit m o then [o] else [].
Theorem observer_only m o : read_only m=true -> effects m o=match o with Read=>[Read] | _=>[] end.
Proof. destruct m,o;cbn;congruence. Qed.
Theorem effects_agree_with_open m o : effects m o=[o] <-> o=Read \/ writable m=true.
Proof. destruct m,o;cbn; intuition congruence. Qed.
Theorem reader_trace ops : flat_map (effects Reader) ops=filter (fun o=>match o with Read=>true|_=>false end) ops.
Proof. induction ops as [|o l IH];[reflexivity|destruct o;cbn;now rewrite IH]. Qed.

(* The export must not offer operations that the held image cannot serve. *)
Definition advertised m discard_supported :=
 (read_only m, admit m Trim && discard_supported, admit m Zero).
Theorem reader_advertisement d : advertised Reader d=(true,false,false).
Proof. reflexivity. Qed.
Theorem writer_advertisement d : advertised Writer d=(false,d,true).
Proof. destruct d;reflexivity. Qed.
