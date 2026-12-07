(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool NArith Strings.String.
Local Open Scope N_scope.
(* Only the read-only, empty xattr namespace in format 1. The memory layer
   has already bounded all writable extents; cap is their total length. *)
Inductive action := BadFrame | Deny | Unsupported | Stale | Inspect.
Inductive test := Shape | Caller | Reserved | LiveNode.
Definition fail t := match t with Shape=>BadFrame|Caller=>Deny|Reserved=>Unsupported|LiveNode=>Stale end.
Definition arg size := if size =? 0 then 8 else size.
Definition satisfied size cap owner clean root live t := match t with
 | Shape=>cap =? arg size | Caller=>owner | Reserved=>clean | LiveNode=>root || live end.
From Stdlib Require Import List.
Import ListNotations.
Definition checks := [Shape;Caller;Reserved;LiveNode].
Fixpoint first (ok:test->bool) xs := match xs with []=>Inspect|t::tl=>if ok t then first ok tl else fail t end.
Definition gate size cap owner clean root live := first (satisfied size cap owner clean root live) checks.
Theorem inspect_exact s c o p r l : gate s c o p r l=Inspect <-> c=arg s /\ o=true /\ p=true /\ (r=true \/ l=true).
Proof. unfold gate, checks;cbn [first satisfied];destruct (N.eqb_spec c (arg s)),o,p,r,l;cbn;intuition congruence. Qed.
Inductive reply := Error | SizeZero | EmptyData.
Definition answer (valid zero:bool) := if valid then if zero then SizeZero else EmptyData else Error.
Theorem bad_metadata_never_empty z : answer false z=Error. Proof. reflexivity. Qed.
Definition bytes r := match r with SizeZero=>8|_=>0 end.
Theorem only_size_writes_body ok z : bytes(answer ok z)=8 <-> ok=true /\ z=true.
Proof. destruct ok,z;cbn;intuition congruence. Qed.
Open Scope string_scope.
Definition reject a := match a with BadFrame=>"return Err(invalid(""LISTXATTR reply capacity""));"|Deny=>"Some(13)"|Unsupported=>"Some(95)"|Stale=>"Some(116)"|Inspect=>"None" end.
Definition cond t := match t with Shape=>"capacity != if size == 0 { 8 } else { size }"|Caller=>"request_owner != owner"|Reserved=>"padding != 0"|LiveNode=>"node != 1 && (node == 0 || credits.count(node) == 0)" end.
Fixpoint emit xs := match xs with []=>"{ "++reject Inspect++" }" | t::tl=>"if "++cond t++" { "++reject(fail t)++" } else "++emit tl end.
Definition payload r := match r with SizeZero=>"Ok(Some([0; 8]))"|EmptyData=>"Ok(None)"|Error=>"Err(5)" end.
Set Printing Width 1000.
Redirect "listxattr-gate" Eval vm_compute in emit checks.
Redirect "listxattr-answer" Eval vm_compute in ("match (valid, size == 0) { (false, _) => "++payload(answer false false)++", (true, true) => "++payload(answer true true)++", (true, false) => "++payload(answer true false)++" }").
