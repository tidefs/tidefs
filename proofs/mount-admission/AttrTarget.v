(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.
(* GETATTR before protocol 7.9 is inode-only. In the extended request a
   present bit, not a nonzero handle, identifies a descriptor operation. *)
Definition handle {H} (extended flagged:bool) (h:H) :=
 if andb extended flagged then Some h else None.
Theorem flagged_exact {H} extended flagged (h:H): handle extended flagged h=Some h <->
 extended=true /\ flagged=true.
Proof. destruct extended,flagged; cbv; intuition congruence. Qed.
(* The ABI version is negotiated by INIT. A missing modern payload cannot
   be silently interpreted as a legacy inode-only request. *)
Inductive decoded (H:Type) := Target (value:option H) | Short.
Arguments Target {H}. Arguments Short {H}.
Definition decode {H} (extended:bool) (body:option (bool*H)) :=
 if extended then match body with Some (flag,h)=>Target (handle true flag h) | None=>Short end
 else Target None.
Theorem modern_requires_body {H} body: @decode H true body=Short <-> body=None.
Proof. destruct body as [[flag h]|];cbn;split;congruence. Qed.
Theorem legacy_node_only {H} body: @decode H false body=Target None.
Proof. reflexivity. Qed.
