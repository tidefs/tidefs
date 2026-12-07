(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool.
Require DeviceReceipt.
Import ListNotations.
Local Open Scope N_scope.
(* fd was opened with the server receipt. The two sysfs sequence samples
   enclose every attribute read. Disk sequence numbers are boot-unique. *)
Record observation := Sample { before:N; after:N; sysbytes:N; fdbytes:N; logical:N; ro:bool }.
Inductive gate := Before | After | SysSize | FdSize | LogicalSize | ReadOnly.
Definition gates := [Before;After;SysSize;FdSize;LogicalSize;ReadOnly].
Definition check seq size block s g := match g with
 | Before=>before s=?seq | After=>after s=?seq | SysSize=>sysbytes s=?size
 | FdSize=>fdbytes s=?size | LogicalSize=>logical s=?block | ReadOnly=>ro s end.
Definition matches seq size block s := forallb (check seq size block s) gates.
Definition report r b a boot fd size block s payload closed :=
 DeviceReceipt.accept r b a boot fd && matches (DeviceReceipt.seq (DeviceReceipt.issued r)) size block s && payload && closed.
Theorem report_exact r b a boot fd size block s payload closed : report r b a boot fd size block s payload closed=true <->
 DeviceReceipt.owns (DeviceReceipt.issued r) b=true /\ DeviceReceipt.owns (DeviceReceipt.issued r) a=true /\
 DeviceReceipt.boot (DeviceReceipt.issued r)=boot /\ DeviceReceipt.seq (DeviceReceipt.issued r)<>0 /\ DeviceReceipt.seq (DeviceReceipt.issued r)=fd /\
 before s=fd /\ after s=fd /\ sysbytes s=size /\ fdbytes s=size /\ logical s=block /\ ro s=true /\ payload=true /\ closed=true.
Proof. unfold report,matches,gates;cbn [forallb check];rewrite !andb_true_iff,DeviceReceipt.opened_exact,!N.eqb_eq;intuition congruence. Qed.
