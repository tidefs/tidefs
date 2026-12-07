(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List Strings.String.
From TideGuest Require Import Descriptor.
Import ListNotations.
Open Scope nat_scope.
(* A complete finite graph family, not a proof about all Rust tables. The
   header always links to node 1. Nodes 1 and 2 independently vary both flag
   bits and their target among all four indices. Node 3 is an empty slot. *)
Definition slot flags target pos n := D pos n (2 <=? flags) (if Nat.odd flags then Some target else None).
Definition oracle f1 j1 f2 j2 n :=
  let table k := match k with
    | 0=>Some (D 1600 16 false (Some 1))
    | 1=>Some (slot f1 j1 1000 n)
    | 2=>Some (slot f2 j2 1008 1)
    | 3=>Some (D 0 0 false None) | _=>None end in
  match walk table 4 [] 0 with Some (_::tail)=>
    match collect (map snd tail) with Some (out,st)=>
      (* Status at node 1, status at node 2 only, or node 1 data + node 2 status. *)
      if addr st =? 1000 then "A"%string else match out with []=>"B"%string | _=>"C"%string end
    | _=>"X"%string end | _=>"X"%string end.
Definition four := [0;1;2;3].
Definition each {A} (f:A->string) (xs:list A) := fold_right String.append EmptyString (map f xs).
Definition cases := each (fun n=>each (fun f1=>each (fun j1=>each (fun f2=>each (fun j2=>oracle f1 j1 f2 j2 n) four) four) four) four) [1;2].
Open Scope string_scope.
Set Printing Width 2000.
Redirect "descriptor-cases" Eval vm_compute in cases.
