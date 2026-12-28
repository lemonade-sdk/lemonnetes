# Merges engine-pins.json's checksums into Lemonade's backend_versions.json, refusing a build Lemonade selects at a
# release engine-pins.json doesn't pin, and a pin that differs from Lemonade's own.
# Usage: perl pin-engines.pl <engine-pins.json> <backend_versions.json>
use strict;
use warnings;
use JSON::PP;

my ($pins_file, $versions_file) = @ARGV;
sub load {
    open my $file, "<", $_[0] or die "$_[0]: $!\n";
    local $/;
    return decode_json(<$file>);
}
my ($pins, $versions) = (load($pins_file), load($versions_file));

for my $build (sort keys %{ $pins->{builds} }) {
    my ($recipe, $backend) = split /\./, $build, 2;
    my $tag = $versions->{$recipe}{$backend} // die "Lemonade selects no $build build\n";
    $pins->{checksums}{github}{ $pins->{builds}{$build} }{$tag}
      or die "engine-pins.json pins no $build build at $tag: run .github/scripts/engine-pins.py\n";
}
my $rocm = $versions->{therock}{version};
$pins->{checksums}{therock}{$rocm}
  or die "engine-pins.json pins no ROCm runtime $rocm: run .github/scripts/engine-pins.py\n";

sub merge {
    my ($into, $from, $at) = @_;
    for my $key (sort keys %$from) {
        if (ref $from->{$key}) {
            merge($into->{$key} //= {}, $from->{$key}, "$at.$key");
        } elsif (defined $into->{$key} && $into->{$key} ne $from->{$key}) {
            die "$at.$key: Lemonade pins $into->{$key}, engine-pins.json $from->{$key}\n";
        } else {
            $into->{$key} = $from->{$key};
        }
    }
}
merge($versions->{checksums} //= {}, $pins->{checksums}, "checksums");

open my $out, ">", $versions_file or die "$versions_file: $!\n";
print $out JSON::PP->new->canonical->indent->space_after->encode($versions);
close $out or die "$versions_file: $!\n";
