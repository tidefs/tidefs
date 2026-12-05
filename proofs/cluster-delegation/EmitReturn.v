(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Strings.String Strings.Ascii Lists.List DecimalString.
Require Import ReturnWire.
Local Open Scope string_scope.
Definition dec n := NilZero.string_of_uint (Nat.to_uint n).
Fixpoint csv ns := match ns with nil => "" | n::nil => dec n | n::rest => dec n ++ ", " ++ csv rest end.
Definition src f := match f with
 | Prologue => "[" ++ csv prefix ++ "]" | Pool => "self.scope.pool" | Peer => "self.scope.holder" | Dataset => "self.scope.dataset"
 | Incarnation => "self.scope.incarnation.get().to_le_bytes()" | Correlation => "self.correlation.get().to_le_bytes()"
 | Term => "self.term.get().to_le_bytes()" | Configuration => "self.config.get().to_le_bytes()"
 | Serial => "self.grant.get().to_le_bytes()" end.
Definition nl := String (ascii_of_nat 10) "".
Fixpoint copies fs i := match fs with nil => "    b" ++ nl ++ "}" | f::rest =>
 let j := i + width f in "    b[" ++ dec i ++ ".." ++ dec j ++ "].copy_from_slice(&" ++ src f ++ ");" ++ nl ++ copies rest j end.
Definition rust := "{" ++ nl ++ "    let mut b = [0; " ++ dec (fold_right Nat.add 0 (map width layout)) ++ "];" ++ nl ++ copies layout 0.
Set Printing Width 10000.
Redirect "return-record" Eval vm_compute in rust.
